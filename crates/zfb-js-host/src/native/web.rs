//! Native halves of the WHATWG `URL`, `TextDecoder` and `structuredClone`
//! shims (#5216). They hold no host authority, so every context gets them,
//! including the config-evaluation host that has no `__zfbHost` bridge.
use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use encoding_rs::{DecoderResult, Encoding};
use url::{quirks, Url};

use v8::{ValueDeserializerHelper, ValueSerializerHelper};

use super::values;

/// Streaming `TextDecoder`s that are between `stream: true` calls. An entry
/// is dropped by the final (flushing) call, by a fatal error, or by `free`.
#[derive(Default)]
pub(super) struct Decoders {
    next: u32,
    live: HashMap<u32, (encoding_rs::Decoder, &'static Encoding)>,
}

pub(super) type DecoderSlot = Rc<RefCell<Decoders>>;

pub(super) fn install(scope: &mut v8::PinScope) -> Result<(), String> {
    let web = v8::Object::new(scope);
    macro_rules! bind {
        ($name:literal, $callback:ident) => {{
            let key = v8::String::new(scope, $name).ok_or("web name allocation failed")?;
            let callback =
                v8::Function::new(scope, $callback).ok_or("web function allocation failed")?;
            if web.create_data_property(scope, key.into(), callback.into()) != Some(true) {
                return Err("web property installation failed".into());
            }
        }};
    }
    bind!("urlParse", url_parse);
    bind!("urlSet", url_set);
    bind!("encodingName", encoding_name);
    bind!("decode", decode);
    bind!("decoderOpen", decoder_open);
    bind!("decoderStep", decoder_step);
    bind!("decoderFree", decoder_free);
    bind!("structuredClone", structured_clone);
    let global = scope.get_current_context().global(scope);
    let key = v8::String::new(scope, "__zfbWeb").ok_or("web global allocation failed")?;
    if global.create_data_property(scope, key.into(), web.into()) != Some(true) {
        return Err("installing __zfbWeb failed".into());
    }
    Ok(())
}

fn guarded(
    scope: &mut v8::PinScope,
    name: &str,
    body: impl FnOnce(&mut v8::PinScope) -> Result<(), String>,
) {
    match catch_unwind(AssertUnwindSafe(|| body(scope))) {
        Ok(Ok(())) => {}
        Ok(Err(message)) => throw_type_error(scope, &message),
        Err(_) => throw_type_error(scope, &format!("native {name} callback failed")),
    }
}

// The config host has no error registry, so these throw plain TypeErrors.
fn throw_type_error(scope: &mut v8::PinScope, message: &str) {
    if let Some(message) = v8::String::new(scope, message) {
        let error = v8::Exception::type_error(scope, message);
        scope.throw_exception(error);
    }
}

fn string(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Result<String, String> {
    value
        .to_string(scope)
        .map(|value| value.to_rust_string_lossy(scope))
        .ok_or_else(|| "string conversion failed".to_string())
}

/// The URL's parts in the order the JS `URL` class reads them.
fn url_parts<'s>(scope: &mut v8::PinScope<'s, '_>, url: &Url) -> Option<v8::Local<'s, v8::Value>> {
    let origin = quirks::origin(url);
    let parts = [
        quirks::href(url),
        origin.as_str(),
        quirks::protocol(url),
        quirks::username(url),
        quirks::password(url),
        quirks::host(url),
        quirks::hostname(url),
        quirks::port(url),
        quirks::pathname(url),
        quirks::search(url),
        quirks::hash(url),
    ];
    let mut elements = Vec::with_capacity(parts.len());
    for part in parts {
        elements.push(v8::String::new(scope, part)?.into());
    }
    Some(v8::Array::new_with_elements(scope, &elements).into())
}

/// `urlParse(input, base?) -> parts | null`: the URL parser of the URL
/// Standard; `null` where `new URL` throws.
fn url_parse(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    guarded(scope, "urlParse", |scope| {
        let input = string(scope, args.get(0))?;
        let base = args.get(1);
        let parsed = if base.is_undefined() {
            Url::parse(&input)
        } else {
            let base = string(scope, base)?;
            match Url::parse(&base) {
                Ok(base) => Url::options().base_url(Some(&base)).parse(&input),
                Err(_) => {
                    rv.set_null();
                    return Ok(());
                }
            }
        };
        match parsed {
            Ok(url) => match url_parts(scope, &url) {
                Some(parts) => rv.set(parts),
                None => return Err("URL allocation failed".into()),
            },
            Err(_) => rv.set_null(),
        }
        Ok(())
    });
}

/// `urlSet(href, name, value) -> parts | null`: one URL setter. A setter the
/// standard ignores returns the unchanged parts; `null` only for an `href`
/// that does not parse, where the setter throws.
fn url_set(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    guarded(scope, "urlSet", |scope| {
        let href = string(scope, args.get(0))?;
        let name = string(scope, args.get(1))?;
        let value = string(scope, args.get(2))?;
        let mut url = Url::parse(&href).map_err(|error| format!("invalid URL record: {error}"))?;
        match name.as_str() {
            "href" => {
                if quirks::set_href(&mut url, &value).is_err() {
                    rv.set_null();
                    return Ok(());
                }
            }
            "protocol" => drop(quirks::set_protocol(&mut url, &value)),
            "username" => drop(quirks::set_username(&mut url, &value)),
            "password" => drop(quirks::set_password(&mut url, &value)),
            "host" => drop(quirks::set_host(&mut url, &value)),
            "hostname" => drop(quirks::set_hostname(&mut url, &value)),
            "port" => drop(quirks::set_port(&mut url, &value)),
            "pathname" => quirks::set_pathname(&mut url, &value),
            "search" => quirks::set_search(&mut url, &value),
            "hash" => quirks::set_hash(&mut url, &value),
            other => return Err(format!("unknown URL setter {other}")),
        }
        match url_parts(scope, &url) {
            Some(parts) => rv.set(parts),
            None => return Err("URL allocation failed".into()),
        }
        Ok(())
    });
}

/// The encoding a `TextDecoder` label names, or `None` for an unknown label
/// and for "replacement", which the constructor also rejects.
fn encoding_for(label: &str) -> Option<&'static Encoding> {
    Encoding::for_label(label.as_bytes()).filter(|encoding| *encoding != encoding_rs::REPLACEMENT)
}

fn encoding_from(
    scope: &mut v8::PinScope,
    value: v8::Local<v8::Value>,
) -> Result<&'static Encoding, String> {
    let label = string(scope, value)?;
    encoding_for(&label).ok_or_else(|| format!("unknown encoding {label}"))
}

/// `encodingName(label) -> name | null`: the lower-case encoding name.
fn encoding_name(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    guarded(scope, "encodingName", |scope| {
        let label = string(scope, args.get(0))?;
        match encoding_for(&label) {
            Some(encoding) => {
                let name = encoding.name().to_ascii_lowercase();
                let name = v8::String::new(scope, &name).ok_or("name allocation failed")?;
                rv.set(name.into());
            }
            None => rv.set_null(),
        }
        Ok(())
    });
}

fn new_decoder(encoding: &'static Encoding, ignore_bom: bool) -> encoding_rs::Decoder {
    // The Encoding Standard's decoder only removes a BOM that matches its own
    // encoding (UTF-8 and UTF-16); it never switches encoding on one.
    if ignore_bom {
        encoding.new_decoder_without_bom_handling()
    } else {
        encoding.new_decoder_with_bom_removal()
    }
}

/// Decode `bytes`; `Err` carries the TypeError message for a fatal decoder.
fn run_decoder(
    decoder: &mut encoding_rs::Decoder,
    encoding: &'static Encoding,
    bytes: &[u8],
    last: bool,
    fatal: bool,
) -> Result<String, String> {
    let capacity = decoder
        .max_utf8_buffer_length(bytes.len())
        .ok_or("decoded text is too long")?;
    let mut out = String::with_capacity(capacity);
    if fatal {
        let (result, _) = decoder.decode_to_string_without_replacement(bytes, &mut out, last);
        match result {
            DecoderResult::InputEmpty => Ok(out),
            DecoderResult::Malformed(_, _) => Err(format!(
                "The encoded data was not valid for encoding {}",
                encoding.name().to_ascii_lowercase()
            )),
            DecoderResult::OutputFull => Err("decoder output buffer was too small".into()),
        }
    } else {
        let (_, _, _) = decoder.decode_to_string(bytes, &mut out, last);
        Ok(out)
    }
}

fn return_text(
    scope: &mut v8::PinScope,
    rv: &mut v8::ReturnValue,
    text: &str,
) -> Result<(), String> {
    let text = v8::String::new(scope, text).ok_or("decoded text is too long for a string")?;
    rv.set(text.into());
    Ok(())
}

/// `decode(label, view, fatal, ignoreBOM) -> string`: one complete decode.
fn decode(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    guarded(scope, "decode", |scope| {
        let encoding = encoding_from(scope, args.get(0))?;
        let bytes = values::copy_view(args.get(1), i32::MAX as usize)?;
        let fatal = args.get(2).boolean_value(scope);
        let ignore_bom = args.get(3).boolean_value(scope);
        let mut decoder = new_decoder(encoding, ignore_bom);
        let text = run_decoder(&mut decoder, encoding, &bytes, true, fatal)?;
        return_text(scope, &mut rv, &text)
    });
}

fn decoders(scope: &mut v8::PinScope) -> Result<DecoderSlot, String> {
    scope
        .get_slot::<DecoderSlot>()
        .cloned()
        .ok_or_else(|| "native decoder state is not installed".into())
}

/// `decoderOpen(label, ignoreBOM) -> id`: a decoder kept for `stream: true`.
fn decoder_open(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    guarded(scope, "decoderOpen", |scope| {
        let encoding = encoding_from(scope, args.get(0))?;
        let ignore_bom = args.get(1).boolean_value(scope);
        let slot = decoders(scope)?;
        let mut table = slot
            .try_borrow_mut()
            .map_err(|_| "native decoder state is busy")?;
        let id = table.next;
        table.next = table.next.wrapping_add(1);
        table
            .live
            .insert(id, (new_decoder(encoding, ignore_bom), encoding));
        rv.set_uint32(id);
        Ok(())
    });
}

/// `decoderStep(id, view, last, fatal) -> string`. A `last` call or a fatal
/// error ends the stream and drops the decoder.
fn decoder_step(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    guarded(scope, "decoderStep", |scope| {
        let id = args
            .get(0)
            .uint32_value(scope)
            .ok_or("invalid decoder id")?;
        let bytes = values::copy_view(args.get(1), i32::MAX as usize)?;
        let last = args.get(2).boolean_value(scope);
        let fatal = args.get(3).boolean_value(scope);
        let slot = decoders(scope)?;
        let result = {
            let mut table = slot
                .try_borrow_mut()
                .map_err(|_| "native decoder state is busy")?;
            let (decoder, encoding) = table.live.get_mut(&id).ok_or("unknown decoder id")?;
            let encoding = *encoding;
            let result = run_decoder(decoder, encoding, &bytes, last, fatal);
            if last || result.is_err() {
                table.live.remove(&id);
            }
            result
        };
        return_text(scope, &mut rv, &result?)
    });
}

fn decoder_free(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    _rv: v8::ReturnValue,
) {
    guarded(scope, "decoderFree", |scope| {
        let id = args
            .get(0)
            .uint32_value(scope)
            .ok_or("invalid decoder id")?;
        let slot = decoders(scope)?;
        let mut table = slot
            .try_borrow_mut()
            .map_err(|_| "native decoder state is busy")?;
        table.live.remove(&id);
        Ok(())
    });
}

struct CloneDelegate;

impl v8::ValueSerializerImpl for CloneDelegate {
    fn throw_data_clone_error<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        message: v8::Local<'s, v8::String>,
    ) {
        let error = v8::Exception::error(scope, message);
        if let (Ok(object), Some(key), Some(name)) = (
            v8::Local::<v8::Object>::try_from(error),
            v8::String::new(scope, "name"),
            v8::String::new(scope, "DataCloneError"),
        ) {
            let _ = object.set(scope, key.into(), name.into());
        }
        scope.throw_exception(error);
    }
}

impl v8::ValueDeserializerImpl for CloneDelegate {}

/// `structuredClone(value) -> clone`, through V8's own serializer (the one
/// Node's `structuredClone` uses). It throws a `DataCloneError`-named Error
/// for a function, a symbol, a WeakMap and other values that cannot be cloned.
fn structured_clone(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    if catch_unwind(AssertUnwindSafe(|| {
        let context = scope.get_current_context();
        let serializer = v8::ValueSerializer::new(scope, Box::new(CloneDelegate));
        serializer.write_header();
        if serializer.write_value(context, args.get(0)) != Some(true) {
            return;
        }
        let data = serializer.release();
        let deserializer = v8::ValueDeserializer::new(scope, Box::new(CloneDelegate), &data);
        if deserializer.read_header(context) != Some(true) {
            return;
        }
        if let Some(value) = deserializer.read_value(context) {
            rv.set(value);
        }
    }))
    .is_err()
    {
        throw_type_error(scope, "native structuredClone callback failed");
    }
}
