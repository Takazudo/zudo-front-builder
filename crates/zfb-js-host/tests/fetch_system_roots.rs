//! SSR `fetch()` trusts the OS certificate store as well as the bundled
//! roots, so a TLS-inspecting proxy's CA (installed in the system store, or
//! named by `SSL_CERT_FILE`) is accepted.
//!
//! A loopback HTTPS server presents a leaf signed by a private CA
//! (`tests/fixtures/private-ca/`). `SSL_CERT_FILE` is process-wide state, so
//! every case runs inside one test, in order, in this dedicated binary.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use zfb_js_host::fetch::{
    build_fetch_client, perform_fetch, FetchConfig, FetchError, FetchRequestSpec, LazyFetchClient,
    RedirectMode, SubrequestCounter,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/private-ca")
        .join(name)
}

async fn spawn_https_server() -> String {
    let certs = CertificateDer::pem_file_iter(fixture("server.pem"))
        .expect("read server.pem")
        .collect::<Result<Vec<_>, _>>()
        .expect("parse server.pem");
    let key = PrivateKeyDer::from_pem_file(fixture("server.key")).expect("read server.key");
    // Deprecated only for lacking post-quantum key exchange; this is a loopback
    // test server and the test's rustls dependency enables only ring.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("server certificate");
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                // A rejected handshake is the expected outcome of the
                // untrusted cases; there is nothing to answer.
                let Ok(mut tls) = acceptor.accept(socket).await else {
                    return;
                };
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = tls
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 7\r\nconnection: close\r\n\r\ntrusted",
                    )
                    .await;
                let _ = tls.shutdown().await;
            });
        }
    });
    format!("https://127.0.0.1:{port}/")
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<String, FetchError> {
    let spec = FetchRequestSpec {
        url: url.to_string(),
        method: "GET".to_string(),
        headers: Vec::new(),
        redirect: RedirectMode::Follow,
        has_body: false,
        timeout_ms: None,
        cancel_id: None,
    };
    let outcome = perform_fetch(
        client,
        &SubrequestCounter::new(),
        &FetchConfig::default(),
        &spec,
        Vec::new(),
    )
    .await?;
    assert_eq!(outcome.status, 200);
    Ok(String::from_utf8(outcome.body).expect("utf-8 body"))
}

fn assert_untrusted(result: Result<String, FetchError>, case: &str) {
    match result {
        Err(FetchError::Transport { cause, .. }) => assert!(
            cause.contains("UnknownIssuer"),
            "{case}: expected an unknown-issuer TLS failure, got: {cause}"
        ),
        other => panic!("{case}: expected an unknown-issuer TLS failure, got {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn fetch_trusts_the_system_store_and_keeps_the_bundled_roots() {
    std::env::remove_var("SSL_CERT_DIR");
    let url = spawn_https_server().await;

    // No CA configured: the private CA is in neither the OS store nor the
    // bundled list.
    std::env::remove_var("SSL_CERT_FILE");
    let client = build_fetch_client().expect("client with the OS store");
    assert_untrusted(fetch(&client, &url).await, "without SSL_CERT_FILE");

    // `SSL_CERT_FILE` names the CA, as for a TLS-inspecting proxy.
    std::env::set_var("SSL_CERT_FILE", fixture("ca.pem"));
    let client = build_fetch_client().expect("client with SSL_CERT_FILE");
    assert_eq!(
        fetch(&client, &url)
            .await
            .expect("trusted through SSL_CERT_FILE"),
        "trusted"
    );

    // An OS store holding only unparseable certificates makes reqwest refuse
    // to build with native roots; the client still builds on the bundled
    // roots and fails the request on trust, not as a missing client.
    std::env::set_var("SSL_CERT_FILE", fixture("invalid.pem"));
    assert!(
        reqwest::Client::builder().use_rustls_tls().build().is_err(),
        "the invalid store must make the native-roots build fail, or this case proves nothing"
    );
    let client = build_fetch_client().expect("bundled-roots fallback");
    assert_untrusted(fetch(&client, &url).await, "with an unusable OS store");

    std::env::remove_var("SSL_CERT_FILE");
}

#[test]
fn the_lazy_client_loads_no_certificates_until_first_use() {
    let lazy = LazyFetchClient::default();
    assert!(!lazy.is_built());
    assert!(lazy.get().is_some());
    assert!(lazy.is_built());
}
