//! Bind errors shared by `zfb dev` and `zfb preview`.

use std::net::SocketAddr;

use crate::diagnostics::PlainReport;

/// Turn a failed `TcpListener::bind` into the error the command returns.
/// A port in use names the flags that fix it; any other failure keeps the
/// plain "failed to bind" chain.
pub(crate) fn bind_error(err: std::io::Error, server: &str, addr: SocketAddr) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::AddrInUse {
        return anyhow::Error::new(port_in_use_report(addr.port()))
            .context(format!("failed to bind {server} server to {addr}"));
    }
    anyhow::Error::new(err).context(format!("failed to bind {server} server to {addr}"))
}

fn port_in_use_report(port: u16) -> PlainReport {
    let other = port.checked_add(1).unwrap_or(port.saturating_sub(1));
    PlainReport {
        headline: format!("port {port} is already in use"),
        notes: Vec::new(),
        help: Some(format!(
            "stop the other process, or pass `--port {other}`, or `--port 0` to pick a free port"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn port_in_use_names_the_next_port_and_port_zero() {
        let err = bind_error(
            std::io::Error::from(std::io::ErrorKind::AddrInUse),
            "dev",
            addr(4112),
        );
        let report = crate::diagnostics::plain_report(&err).expect("plain report");
        assert_eq!(report.headline, "port 4112 is already in use");
        let help = report.help.unwrap();
        assert!(help.contains("`--port 4113`"), "{help}");
        assert!(help.contains("`--port 0`"), "{help}");
    }

    #[test]
    fn highest_port_suggests_the_one_below() {
        let help = port_in_use_report(u16::MAX).help.unwrap();
        assert!(help.contains("`--port 65534`"), "{help}");
    }

    #[test]
    fn other_bind_failures_keep_the_plain_chain() {
        let err = bind_error(
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            "preview",
            addr(80),
        );
        assert!(crate::diagnostics::plain_report(&err).is_none());
        assert_eq!(
            err.to_string(),
            "failed to bind preview server to 127.0.0.1:80"
        );
    }
}
