//! One HTTP/1.1 request as Node's parser accepts it: strict about line ends,
//! names and lengths, because a request that two programs read differently is
//! how one of them gets tricked.
use bytes::{Buf, Bytes, BytesMut};

/// Node counts the URL and all header names and values.
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_EXTENSION_BYTES: usize = 16 * 1024;

const METHODS: [&str; 35] = [
    "ACL",
    "BIND",
    "CHECKOUT",
    "CONNECT",
    "COPY",
    "DELETE",
    "GET",
    "HEAD",
    "LINK",
    "LOCK",
    "M-SEARCH",
    "MERGE",
    "MKACTIVITY",
    "MKCALENDAR",
    "MKCOL",
    "MOVE",
    "NOTIFY",
    "OPTIONS",
    "PATCH",
    "POST",
    "PROPFIND",
    "PROPPATCH",
    "PURGE",
    "PUT",
    "QUERY",
    "REBIND",
    "REPORT",
    "SEARCH",
    "SOURCE",
    "SUBSCRIBE",
    "TRACE",
    "UNBIND",
    "UNLINK",
    "UNLOCK",
    "UNSUBSCRIBE",
];

/// The answer to something that is not a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Malformed {
    BadRequest,
    HeaderOverflow,
    ExtensionOverflow,
}

impl Malformed {
    pub fn response(self) -> &'static [u8] {
        match self {
            Self::BadRequest => b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n",
            Self::HeaderOverflow => b"HTTP/1.1 431 Request Header Fields Too Large\r\nConnection: close\r\n\r\n",
            Self::ExtensionOverflow => b"HTTP/1.1 413 Payload Too Large\r\nConnection: close\r\n\r\n",
        }
    }
}

#[derive(Debug)]
pub struct Head {
    pub method: &'static str,
    pub url: String,
    pub is_http_1_1: bool,
    pub keep_alive: bool,
    pub has_host: bool,
    /// Header text is Latin-1.
    pub authorization: Option<String>,
    pub expect: Option<String>,
    pub body: Body,
}

/// What is still to be read of a body.
#[derive(Debug)]
pub enum Body {
    Done,
    Sized(u64),
    ChunkSize,
    ChunkData(u64),
    ChunkEnd,
    Trailer(usize),
}

fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

/// The line that starts at `start` without its CRLF, and where the next one
/// starts. `Ok(None)`: more bytes are needed.
fn line(buffer: &[u8], start: usize) -> Result<Option<(&[u8], usize)>, Malformed> {
    let rest = &buffer[start..];
    let Some(end) = rest.iter().position(|byte| matches!(byte, b'\r' | b'\n')) else { return Ok(None) };
    match (rest[end], rest.get(end + 1)) {
        (b'\r', Some(b'\n')) => Ok(Some((&rest[..end], start + end + 2))),
        (b'\r', None) => Ok(None),
        _ => Err(Malformed::BadRequest),
    }
}

/// `method SP url SP HTTP/x.y`, or as much of it as has arrived.
fn request_line(text: &[u8], complete: bool) -> Result<Option<(&'static str, String, (u8, u8))>, Malformed> {
    let mut parts = text.splitn(3, |byte| *byte == b' ');
    let name = parts.next().unwrap_or_default();
    let url = parts.next();
    let method = METHODS.iter().find(|method| if url.is_some() { method.as_bytes() == name } else { method.as_bytes().starts_with(name) });
    let (Some(method), true) = (method, url.is_some() || !complete) else { return Err(Malformed::BadRequest) };
    let Some(url) = url else { return Ok(None) };
    let version = parts.next();
    let starts_well = url.first().is_none_or(|first| matches!(first, b'/' | b'*') || first.is_ascii_alphabetic() || *method == "CONNECT");
    if !starts_well || url.iter().any(|byte| *byte < b' ' || *byte == 0x7F) || url.is_empty() && version.is_some() {
        return Err(Malformed::BadRequest);
    }
    let Some(version) = version else {
        // A request line without a version is the whole request of HTTP/0.9.
        return Ok(if complete && !url.is_empty() { Some((method, latin1(url), (0, 9))) } else { None });
    };
    let numbers = match version {
        b"HTTP/1.1" => (1, 1),
        b"HTTP/1.0" => (1, 0),
        b"HTTP/0.9" => (0, 9),
        b"HTTP/2.0" => (2, 0),
        _ if !complete && [b"HTTP/1.1", b"HTTP/1.0", b"HTTP/0.9", b"HTTP/2.0"].iter().any(|known| known.starts_with(version)) => return Ok(None),
        _ => return Err(Malformed::BadRequest),
    };
    Ok(Some((method, latin1(url), numbers)))
}

/// Reads the head at the start of `buffer` and removes it once it is complete.
pub fn take_head(buffer: &mut BytesMut) -> Result<Option<Head>, Malformed> {
    while buffer.starts_with(b"\r\n") {
        buffer.advance(2);
    }
    if buffer.is_empty() || &buffer[..] == b"\r" {
        return Ok(None);
    }
    let overflow = |size: usize| if size >= MAX_HEAD_BYTES { Err(Malformed::HeaderOverflow) } else { Ok(()) };
    let Some((first, mut position)) = line(buffer, 0)? else {
        request_line(buffer.strip_suffix(b"\r").unwrap_or(buffer), false)?;
        return overflow(buffer.len()).map(|()| None);
    };
    let Some((method, url, version)) = request_line(first, true)? else { return Err(Malformed::BadRequest) };
    let simple = !first.ends_with(b"HTTP/0.9") && version == (0, 9);
    let mut head =
        Head { method, is_http_1_1: version == (1, 1), keep_alive: false, has_host: false, authorization: None, expect: None, body: Body::Done, url };
    let mut size = head.url.len();
    let (mut close, mut keep_alive, mut length, mut chunked) = (false, false, None, None);
    // An HTTP/0.9 request has no headers.
    loop {
        if simple {
            break;
        }
        let Some((field, next)) = line(buffer, position)? else {
            let rest = &buffer[position..];
            // The name must be right even before its line is complete.
            let name = rest.split(|byte| *byte == b':').next().unwrap_or_default();
            if name.iter().any(|byte| !is_token(*byte) && *byte != b'\r') {
                return Err(Malformed::BadRequest);
            }
            return overflow(size + rest.len()).map(|()| None);
        };
        position = next;
        if field.is_empty() {
            break;
        }
        let Some(colon) = field.iter().position(|byte| *byte == b':') else { return Err(Malformed::BadRequest) };
        let (name, value) = (&field[..colon], field[colon + 1..].trim_ascii());
        // A continued line starts with a space, which is no name either.
        if name.is_empty() || !name.iter().all(|byte| is_token(*byte)) || value.iter().any(|byte| *byte < b' ' && *byte != b'\t' || *byte == 0x7F) {
            return Err(Malformed::BadRequest);
        }
        size += name.len() + value.len();
        overflow(size)?;
        match name.to_ascii_lowercase().as_slice() {
            b"host" => head.has_host = true,
            b"authorization" => {
                head.authorization.get_or_insert_with(|| latin1(value));
            }
            b"expect" => {
                head.expect.get_or_insert_with(|| latin1(value));
            }
            b"connection" | b"proxy-connection" => {
                for option in value.split(|byte| *byte == b',') {
                    let option = option.trim_ascii();
                    close |= option.eq_ignore_ascii_case(b"close");
                    keep_alive |= option.eq_ignore_ascii_case(b"keep-alive");
                }
            }
            b"content-length" => {
                let digits = std::str::from_utf8(value).ok().filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()));
                let count = digits.and_then(|digits| digits.parse::<u64>().ok());
                if count.is_none() || length.is_some() || chunked.is_some() {
                    return Err(Malformed::BadRequest);
                }
                length = count;
            }
            b"transfer-encoding" => {
                let last = value.rsplit(|byte| *byte == b',').next().unwrap_or_default().trim_ascii();
                if length.is_some() {
                    return Err(Malformed::BadRequest);
                }
                chunked = Some(last.eq_ignore_ascii_case(b"chunked"));
            }
            _ => {}
        }
    }
    head.keep_alive = if version.0 > 0 && version.1 > 0 { !close } else { keep_alive };
    head.body = match (chunked, length) {
        (Some(true), _) => Body::ChunkSize,
        // The end of such a request cannot be known.
        (Some(false), _) => return Err(Malformed::BadRequest),
        (None, None | Some(0)) => Body::Done,
        (None, Some(length)) => Body::Sized(length),
    };
    buffer.advance(position);
    Ok(Some(head))
}

impl Body {
    pub fn is_done(&self) -> bool {
        matches!(self, Self::Done)
    }

    /// The next part of the body that `buffer` holds. `Ok(None)`: the body is
    /// complete, or more bytes are needed.
    pub fn take(&mut self, buffer: &mut BytesMut) -> Result<Option<Bytes>, Malformed> {
        loop {
            match self {
                Self::Done => return Ok(None),
                Self::Sized(left) | Self::ChunkData(left) => {
                    if buffer.is_empty() {
                        return Ok(None);
                    }
                    let count = usize::try_from(*left).unwrap_or(usize::MAX).min(buffer.len());
                    *left -= count as u64;
                    let part = buffer.split_to(count).freeze();
                    if *left == 0 {
                        *self = if matches!(self, Self::Sized(_)) { Self::Done } else { Self::ChunkEnd };
                    }
                    return Ok(Some(part));
                }
                Self::ChunkSize => {
                    let digits = buffer.iter().take_while(|byte| byte.is_ascii_hexdigit()).count();
                    let after = buffer.get(digits);
                    if digits > 16 || after.is_some_and(|byte| digits == 0 || !matches!(byte, b'\r' | b';')) {
                        return Err(Malformed::BadRequest);
                    }
                    let Some((text, next)) = line(buffer, 0)? else {
                        return if buffer.len() > MAX_EXTENSION_BYTES { Err(Malformed::ExtensionOverflow) } else { Ok(None) };
                    };
                    let size = std::str::from_utf8(&text[..digits]).ok().and_then(|digits| u64::from_str_radix(digits, 16).ok());
                    let Some(size) = size else { return Err(Malformed::BadRequest) };
                    buffer.advance(next);
                    *self = if size == 0 { Self::Trailer(0) } else { Self::ChunkData(size) };
                }
                Self::ChunkEnd => {
                    if !b"\r\n".starts_with(&buffer[..buffer.len().min(2)]) {
                        return Err(Malformed::BadRequest);
                    }
                    if buffer.len() < 2 {
                        return Ok(None);
                    }
                    buffer.advance(2);
                    *self = Self::ChunkSize;
                }
                Self::Trailer(size) => {
                    let Some((field, next)) = line(buffer, 0)? else {
                        return if *size + buffer.len() >= MAX_HEAD_BYTES { Err(Malformed::HeaderOverflow) } else { Ok(None) };
                    };
                    let (last, valid) = (field.is_empty(), field.iter().position(|byte| *byte == b':').is_some_and(|colon| colon > 0));
                    if !last && !valid {
                        return Err(Malformed::BadRequest);
                    }
                    *size += next;
                    if *size >= MAX_HEAD_BYTES {
                        return Err(Malformed::HeaderOverflow);
                    }
                    buffer.advance(next);
                    if last {
                        *self = Self::Done;
                    }
                }
            }
        }
    }
}
