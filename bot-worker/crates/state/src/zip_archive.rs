//! Extracting a ZIP the user sent. Reads the central directory itself: names
//! must stay raw until their encoding is known, stale Unicode metadata must be
//! ignored and repeated names refused. The rules follow the reader the
//! original uses, so the same archives are accepted and refused.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::ops::Range;

use encoding_rs::GB18030;
use flate2::{Crc, Decompress, FlushDecompress, Status};
use tb_js::{JsError, Res, path, re, string};

use tb_locale::host_t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveErrorCode {
    Invalid,
    Encrypted,
    Name,
    Path,
    Duplicate,
    Limit,
}

impl ArchiveErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Encrypted => "encrypted",
            Self::Name => "name",
            Self::Path => "path",
            Self::Duplicate => "duplicate",
            Self::Limit => "limit",
        }
    }

    /// Doubles as the key of the message catalogs.
    fn message(self) -> &'static str {
        match self {
            Self::Encrypted => "这个 ZIP 需要密码。请先解密，或直接发送里面的文件。",
            Self::Name => "这个 ZIP 的文件名编码无效。请使用 UTF-8 文件名重新压缩后发送。",
            Self::Path => "这个 ZIP 包含不安全的文件路径或符号链接，未解压。请重新打包普通文件。",
            Self::Duplicate => "这个 ZIP 中有重名或冲突的文件路径，未覆盖任何文件。请整理文件名后重新压缩。",
            Self::Limit => "这个 ZIP 解压后超过 500 MiB 或 10,000 个条目，请拆分后发送。",
            Self::Invalid => "无法完整读取这个 ZIP，可能已损坏或使用了不支持的压缩方式。请重新压缩后发送，或直接发送里面的文件。",
        }
    }
}

/// Why an archive was refused, and what the system said if it was that.
struct Refusal(ArchiveErrorCode, Option<String>);

type Read<T> = Result<T, Refusal>;

impl From<ArchiveErrorCode> for Refusal {
    fn from(code: ArchiveErrorCode) -> Self {
        Self(code, None)
    }
}

impl From<std::io::Error> for Refusal {
    fn from(error: std::io::Error) -> Self {
        Self(ArchiveErrorCode::Invalid, Some(error.to_string()))
    }
}

fn invalid<T>(detail: &str) -> Read<T> {
    Err(Refusal(ArchiveErrorCode::Invalid, Some(detail.to_owned())))
}

const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
const MAX_ENTRIES: usize = 10_000;
const MAX_TOTAL: u64 = 500 * 1024 * 1024;
const MAX_SAFE: u64 = (1 << 53) - 1;

const LOCAL_HEADER: usize = 30;
const CENTRAL_HEADER: usize = 46;
const END_HEADER: usize = 22;
const LOCATOR_64: usize = 20;
const END_HEADER_64: usize = 56;
const LOCAL_MARK: u32 = 0x0403_4b50;
const CENTRAL_MARK: u32 = 0x0201_4b50;
const END_MARK: u32 = 0x0605_4b50;
const LOCATOR_64_MARK: u32 = 0x0706_4b50;
const END_64_MARK: u32 = 0x0606_4b50;

const ENCRYPTED: u16 = 1;
/// Checksum and sizes follow the data instead of standing in the local header.
const DESCRIPTOR: u16 = 8;
const UTF8_NAME: u16 = 0x800;

fn u16_at(data: &[u8], at: usize) -> u16 {
    data.get(at..at + 2).map_or(0, |bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4).map_or(0, |bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Refuses what a JavaScript number cannot hold exactly.
fn u64_at(data: &[u8], at: usize) -> Read<u64> {
    let value = u64::from(u32_at(data, at)) | u64::from(u32_at(data, at + 4)) << 32;
    if value > MAX_SAFE { invalid("zip64 value too large") } else { Ok(value) }
}

/// `buffer.slice(start, start + length)`: shorter at the end of the data.
fn slice(data: &[u8], start: usize, length: usize) -> &[u8] {
    &data[start.min(data.len())..start.saturating_add(length).min(data.len())]
}

struct Entry<'a> {
    raw_name: &'a [u8],
    extra: &'a [u8],
    flags: u16,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    attributes: u32,
    offset: u64,
}

/// `(entries, start)` of the central directory.
fn find_directory(data: &[u8]) -> Read<(u64, u64)> {
    let Some(last) = data.len().checked_sub(END_HEADER) else { return invalid("no end header") };
    let oldest = last.saturating_sub(0xffff);
    let (mut lowest, mut at, mut found) = (oldest, last, None);
    loop {
        match u32_at(data, at) {
            END_MARK => {
                found = Some((at, false));
                // A zip64 locator can only stand directly before it.
                lowest = at.saturating_sub(LOCATOR_64);
            }
            LOCATOR_64_MARK => lowest = oldest,
            END_64_MARK => {
                found = Some((at, true));
                break;
            }
            _ => {}
        }
        if at <= lowest {
            break;
        }
        at -= 1;
    }
    match found {
        None => invalid("no end header"),
        Some((at, false)) => Ok((u16_at(data, at + 8).into(), u32_at(data, at + 16).into())),
        Some((at, true)) => {
            let length = u64_at(data, at + 4)?.saturating_add(12);
            let record = slice(data, at, usize::try_from(length).unwrap_or(usize::MAX));
            if record.len() < END_HEADER_64 {
                return invalid("bad zip64 end header");
            }
            u64_at(record, 32)?;
            u64_at(record, 40)?;
            Ok((u64_at(record, 24)?, u64_at(record, 48)?))
        }
    }
}

impl Entry<'_> {
    /// Sizes and offset that do not fit the header. As in the original, each
    /// is only read from its place in a complete record and cut to 32 bits.
    fn read_zip64(&mut self) -> Read<()> {
        let mut at = 0;
        while at + 4 < self.extra.len() {
            let (id, length) = (u16_at(self.extra, at), usize::from(u16_at(self.extra, at + 2)));
            let part = slice(self.extra, at + 4, length);
            at += 4 + length;
            if id != 1 {
                continue;
            }
            for (start, field) in [(0, &mut self.size), (8, &mut self.compressed), (16, &mut self.offset)] {
                if part.len() >= start + 8 {
                    let value = u64_at(part, start)?;
                    if *field == u64::from(u32::MAX) {
                        *field = value & u64::from(u32::MAX);
                    }
                }
            }
        }
        Ok(())
    }
}

fn read_entries(data: &[u8]) -> Read<Vec<Entry<'_>>> {
    let (count, start) = find_directory(data)?;
    let room = usize::try_from(start).ok().and_then(|start| data.len().checked_sub(start));
    let Some(room) = room.filter(|room| count <= (room / CENTRAL_HEADER) as u64) else { return invalid("too many entries") };
    if count > MAX_ENTRIES as u64 {
        return Err(ArchiveErrorCode::Limit.into());
    }
    let mut at = data.len() - room;
    let mut entries = Vec::new();
    let mut names = HashSet::new();
    for _ in 0..count {
        let header = slice(data, at, CENTRAL_HEADER);
        if header.len() != CENTRAL_HEADER || u32_at(header, 0) != CENTRAL_MARK {
            return invalid("bad central header");
        }
        let raw_name = slice(data, at + CENTRAL_HEADER, u16_at(header, 28).into());
        let after_name = at + CENTRAL_HEADER + raw_name.len();
        let extra = slice(data, after_name, u16_at(header, 30).into());
        let comment = slice(data, after_name + extra.len(), u16_at(header, 32).into());
        at = after_name + extra.len() + comment.len();
        let mut entry = Entry {
            raw_name,
            extra,
            flags: u16_at(header, 8),
            method: u16_at(header, 10),
            crc: u32_at(header, 16),
            compressed: u32_at(header, 20).into(),
            size: u32_at(header, 24).into(),
            attributes: u32_at(header, 38),
            offset: u32_at(header, 42).into(),
        };
        entry.read_zip64()?;
        if !names.insert(raw_name) {
            return Err(ArchiveErrorCode::Duplicate.into());
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn checksum(data: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(data);
    crc.sum()
}

fn utf8(raw: &[u8]) -> Read<String> {
    std::str::from_utf8(raw).map(str::to_owned).map_err(|_| ArchiveErrorCode::Name.into())
}

fn chinese_name(raw: &[u8]) -> Option<Cow<'_, str>> {
    GB18030.decode_without_bom_handling_and_without_replacement(raw).filter(|name| re!(r"\p{Script=Han}", "u").test(name))
}

fn entry_name(entry: &Entry) -> Read<String> {
    let raw = entry.raw_name;
    if entry.flags & UTF8_NAME != 0 {
        return utf8(raw);
    }
    // Info-ZIP Unicode Path Extra Field: only trust version 1 with a matching
    // CRC of the original name. Ignore stale metadata rather than renaming it.
    let mut at = 0;
    while at + 4 <= entry.extra.len() {
        let end = at + 4 + usize::from(u16_at(entry.extra, at + 2));
        let Some(field) = entry.extra.get(at + 4..end) else { return invalid("bad extra field") };
        if u16_at(entry.extra, at) == 0x7075 && field.len() >= 5 && field[0] == 1 && u32_at(field, 1) == checksum(raw) {
            return utf8(&field[5..]);
        }
        at = end;
    }
    // Many tools omit the UTF-8 flag; older Chinese Windows tools use GBK.
    // Without metadata legacy encodings are ambiguous. Prefer valid UTF-8,
    // then a strictly decoded Chinese name, then the ZIP legacy CP437 mapping.
    if let Ok(name) = std::str::from_utf8(raw) {
        return Ok(name.to_owned());
    }
    if let Some(name) = chinese_name(raw) {
        return Ok(name.into_owned());
    }
    let legacy = |byte: &u8| if byte.is_ascii() { char::from(*byte) } else { CP437.chars().nth(usize::from(byte - 128)).unwrap_or_default() };
    Ok(raw.iter().map(legacy).collect())
}

/// Names Windows would open as a device or an alternate data stream.
fn is_windows_special(part: &str) -> bool {
    let bare = part.trim_end_matches([' ', '.']);
    part.contains(':') || re!(r"^(?:con|prn|aux|nul|conin\$|conout\$|com[1-9¹²³]|lpt[1-9¹²³])(?:\.|$)", "i").test(bare)
}

fn is_unsafe(name: &str) -> bool {
    name.is_empty()
        || name.contains(|ch: char| ch < ' ')
        || name.starts_with('/')
        || re!("^[A-Za-z]:").test(name)
        || name.split('/').any(|part| part == ".." || (cfg!(windows) && is_windows_special(part)))
}

/// The compressed bytes and the checksum their content must have.
fn locate<'a>(data: &'a [u8], entry: &Entry) -> Read<(&'a [u8], u32)> {
    let header = usize::try_from(entry.offset).ok().and_then(|at| data.get(at..)?.get(..LOCAL_HEADER));
    let Some(header) = header.filter(|header| u32_at(header, 0) == LOCAL_MARK) else { return invalid("bad local header") };
    let start = entry.offset + (LOCAL_HEADER + usize::from(u16_at(header, 26)) + usize::from(u16_at(header, 28))) as u64;
    let range: Option<Range<usize>> = usize::try_from(start).ok().zip(usize::try_from(start.saturating_add(entry.compressed)).ok()).map(|(from, to)| from..to);
    let Some(content) = range.and_then(|range| data.get(range)) else { return invalid("data outside the archive") };
    if (content.is_empty() || entry.size == 0) && (entry.crc != 0 || u16_at(header, 8) != entry.method) {
        return invalid("invalid empty entry");
    }
    // The directory is authoritative once either header defers to a descriptor.
    let deferred = (entry.flags | u16_at(header, 6)) & DESCRIPTOR != 0;
    Ok((content, if deferred { entry.crc } else { u32_at(header, 14) }))
}

/// Refuses to produce more than the declared size.
fn inflate(mut input: &[u8], declared: u64) -> Read<Vec<u8>> {
    let most = usize::try_from(declared).map_err(|_| ArchiveErrorCode::Limit)?;
    let mut output = Vec::with_capacity(most.min(64 * 1024));
    let mut buffer = [0u8; 32 * 1024];
    let mut stream = Decompress::new(false);
    loop {
        // Finish assumes the whole output fits in the first supplied buffer.
        // Stream instead, allowing one extra byte to detect a wrong size.
        let (consumed, produced) = (stream.total_in(), stream.total_out());
        let room = (most - output.len()).saturating_add(1).min(buffer.len());
        let status = stream
            .decompress(input, &mut buffer[..room], FlushDecompress::None)
            .map_err(|error| Refusal(ArchiveErrorCode::Invalid, Some(error.to_string())))?;
        let read = (stream.total_in() - consumed) as usize;
        let written = (stream.total_out() - produced) as usize;
        if written > most - output.len() {
            return invalid("more data than declared");
        }
        output.extend_from_slice(&buffer[..written]);
        if status == Status::StreamEnd {
            return Ok(output);
        }
        if read == 0 && written == 0 {
            return invalid("unexpected end of data");
        }
        input = &input[read..];
    }
}

fn content<'a>(data: &'a [u8], entry: &Entry) -> Read<Cow<'a, [u8]>> {
    let (packed, crc) = locate(data, entry)?;
    let bytes = match entry.method {
        0 => Cow::Borrowed(packed),
        8 => Cow::Owned(inflate(packed, entry.size)?),
        _ => return invalid("unknown compression method"),
    };
    if bytes.len() as u64 != entry.size {
        return invalid("unexpected size");
    }
    if checksum(&bytes) != crc { invalid("bad checksum") } else { Ok(bytes) }
}

fn extract(archive_path: &str, target_dir: &str) -> Read<()> {
    let data = std::fs::read(archive_path)?;
    let entries = read_entries(&data)?;
    let root = path::resolve(&[target_dir]);
    let mut destinations: HashMap<String, bool> = HashMap::new();
    let mut planned = Vec::new();
    let mut total = 0u64;
    // Validate every decoded path before writing any file. Keep duplicate-name
    // rejection; never "fix" Chinese filenames by allowing silent overwrites.
    for entry in &entries {
        if entry.flags & ENCRYPTED != 0 {
            return Err(ArchiveErrorCode::Encrypted.into());
        }
        let name = entry_name(entry)?.replace('\\', "/");
        if is_unsafe(&name) {
            return Err(ArchiveErrorCode::Path.into());
        }
        // A GB18030 trail byte can be 0x5c. Unicode Path may also replace the suffix.
        let is_directory = name.ends_with('/');
        // Only an original directory with nonempty metadata may skip its payload.
        // A Unicode override that turns a file into a directory still owes the
        // same size, decompression and checksum checks as the original file.
        let directory_data = is_directory && entry.compressed > 0 && entry.size > 0 && entry_name(&Entry { extra: &[], ..*entry })?.ends_with(['/', '\\']);
        if !directory_data {
            total = total.saturating_add(entry.size);
            if total > MAX_TOTAL {
                return Err(ArchiveErrorCode::Limit.into());
            }
        }
        let destination = path::resolve(&[&root, &name]);
        let relative = path::relative(&root, &destination);
        if relative.is_empty() && is_directory {
            if !directory_data {
                content(&data, entry)?;
            }
            continue; // ordinary ./ root marker
        }
        let outside = relative.is_empty() || relative == ".." || relative.starts_with("../") || relative.starts_with("..\\") || path::is_absolute(&relative);
        let is_link = (entry.attributes >> 16) & 0xf000 == 0xa000;
        if outside || is_link {
            return Err(ArchiveErrorCode::Path.into());
        }
        let key = string::nfc(&relative).to_lowercase();
        if destinations.get(&key).is_some_and(|was_directory| !(is_directory && *was_directory)) {
            return Err(ArchiveErrorCode::Duplicate.into());
        }
        destinations.insert(key, is_directory);
        planned.push((entry, destination, is_directory, directory_data));
    }
    std::fs::create_dir_all(&root)?;
    for (entry, destination, is_directory, directory_data) in planned {
        if is_directory {
            if !directory_data {
                content(&data, entry)?;
            }
            std::fs::create_dir_all(&destination)?;
            continue;
        }
        let bytes = content(&data, entry)?;
        std::fs::create_dir_all(path::dirname(&destination))?;
        std::fs::OpenOptions::new().write(true).create_new(true).open(&destination)?.write_all(&bytes)?;
    }
    Ok(())
}

/// Extracts an archive into a directory that the caller removes on failure.
/// Fails with an `ArchiveReadError` whose code is an `ArchiveErrorCode`.
pub async fn extract_zip_archive(archive_path: &str, target_dir: &str) -> Res {
    let (archive, target) = (archive_path.to_owned(), target_dir.to_owned());
    let done = tokio::task::spawn_blocking(move || extract(&archive, &target)).await;
    let Refusal(code, detail) = match done {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(refusal)) => refusal,
        Err(error) => Refusal(ArchiveErrorCode::Invalid, Some(error.to_string())),
    };
    let error = JsError::class(&["ArchiveReadError"], format!("Archive extraction failed: {}", code.as_str())).with_code(code.as_str()).with_data(code);
    Err(match detail {
        Some(detail) => error.with_cause(JsError::new(detail)),
        None => error,
    })
}

/// What to tell the user when an error is, or was caused by, a refused archive.
pub fn archive_read_error_message(error: &JsError, locale: &str) -> Option<String> {
    std::iter::successors(Some(error), |error| error.cause())
        .take(4)
        .find(|error| error.is("ArchiveReadError"))
        .and_then(|error| error.data::<ArchiveErrorCode>())
        .map(|code| host_t(locale, code.message(), &[]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(raw: &[u8], unicode: Option<&str>, method: u16, crc: u32, bytes: &[u8]) -> Vec<u8> {
        let mut extra = Vec::new();
        if let Some(name) = unicode {
            extra.extend(0x7075u16.to_le_bytes());
            extra.extend(((5 + name.len()) as u16).to_le_bytes());
            extra.push(1);
            extra.extend(checksum(raw).to_le_bytes());
            extra.extend(name.as_bytes());
        }
        let mut data = vec![0; LOCAL_HEADER];
        data[..4].copy_from_slice(&LOCAL_MARK.to_le_bytes());
        data[8..10].copy_from_slice(&method.to_le_bytes());
        data[14..18].copy_from_slice(&crc.to_le_bytes());
        for offset in [18, 22] {
            data[offset..offset + 4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        }
        data[26..28].copy_from_slice(&(raw.len() as u16).to_le_bytes());
        data.extend(raw);
        data.extend(bytes);
        let start = data.len();
        let mut central = [0; CENTRAL_HEADER];
        central[..4].copy_from_slice(&CENTRAL_MARK.to_le_bytes());
        central[6..30].copy_from_slice(&data[4..28]);
        central[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
        data.extend(central);
        data.extend(raw);
        data.extend(extra);
        let mut end = [0; END_HEADER];
        end[..4].copy_from_slice(&END_MARK.to_le_bytes());
        end[8] = 1;
        end[10] = 1;
        end[12..16].copy_from_slice(&((data.len() - start) as u32).to_le_bytes());
        end[16..20].copy_from_slice(&(start as u32).to_le_bytes());
        data.extend(end);
        data
    }

    #[test]
    fn directory_markers_follow_the_decoded_name() {
        let (name, _, errors) = GB18030.encode("乗");
        assert!(!errors);
        assert_eq!(name.last(), Some(&0x5c));
        for (raw, unicode, expected, bytes) in
            [(name.as_ref(), None, "乗", b"file".as_slice()), (b"legacy\\", Some("资料/报告"), "资料/报告", b"data"), (b"legacy", Some("目录/"), "目录", b"")]
        {
            let root = crate::testing::temp("zip-name");
            let file = root.join("test.zip");
            std::fs::write(&file, archive(raw, unicode, 0, checksum(bytes), bytes)).unwrap();
            assert!(extract(&file, &root.join("out")).is_ok());
            let path = root.join(&format!("out/{expected}"));
            if bytes.is_empty() {
                assert!(std::path::Path::new(&path).is_dir());
            } else {
                assert_eq!(std::fs::read(path).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn a_unicode_directory_marker_cannot_discard_an_unchecked_file() {
        let root = crate::testing::temp("zip-unicode-directory");
        let file = root.join("test.zip");
        for (index, suffix) in ["/", "\\"].iter().enumerate() {
            let name = format!("中文{suffix}");
            let (chinese, _, _) = GB18030.encode("乗");
            let raw = if index == 0 { b"report".as_slice() } else { chinese.as_ref() };
            let make = |crc| archive(raw, Some(&name), 0, crc, b"data");
            std::fs::write(&file, make(0)).unwrap();
            assert!(matches!(extract(&file, &root.join("bad")), Err(Refusal(ArchiveErrorCode::Invalid, _))));
            let mut oversized = make(checksum(b"data"));
            let central = LOCAL_HEADER + raw.len() + b"data".len();
            oversized[central + 24..central + 28].copy_from_slice(&(MAX_TOTAL as u32 + 1).to_le_bytes());
            std::fs::write(&file, oversized).unwrap();
            assert!(matches!(extract(&file, &root.join("large")), Err(Refusal(ArchiveErrorCode::Limit, _))));
            std::fs::write(&file, make(checksum(b"data"))).unwrap();
            let folder = format!("ok{index}");
            assert!(extract(&file, &root.join(&folder)).is_ok());
            assert!(std::path::Path::new(&root.join(&format!("{folder}/中文"))).is_dir());
        }
    }

    #[test]
    fn a_valid_empty_deflate_stream_can_mark_a_directory() {
        let root = crate::testing::temp("zip-empty-stream");
        let file = root.join("test.zip");
        let mut bytes = archive(b"empty/", None, 8, 0, &[3, 0]);
        let central = LOCAL_HEADER + b"empty/".len() + 2;
        bytes[22..26].fill(0);
        bytes[central + 24..central + 28].fill(0);
        std::fs::write(&file, &bytes).unwrap();
        assert!(extract(&file, &root.join("out")).is_ok());
        assert!(std::path::Path::new(&root.join("out/empty")).is_dir());
        bytes[14] = 1;
        std::fs::write(&file, &bytes).unwrap();
        assert!(matches!(extract(&file, &root.join("bad")), Err(Refusal(ArchiveErrorCode::Invalid, _))));
    }

    #[test]
    fn empty_files_still_require_a_valid_method_stream_and_checksum() {
        for (method, crc) in [(0, 1), (99, 0), (8, 0), (0, 0)] {
            let root = crate::testing::temp("zip-empty");
            let file = root.join("test.zip");
            std::fs::write(&file, archive(b"empty", None, method, crc, b"")).unwrap();
            let result = extract(&file, &root.join("out"));
            if method == 0 && crc == 0 {
                assert!(result.is_ok());
                assert!(std::fs::read(root.join("out/empty")).unwrap().is_empty());
            } else {
                assert!(matches!(result, Err(Refusal(ArchiveErrorCode::Invalid, _))));
                std::fs::write(&file, archive(b"empty/", None, method, crc, b"")).unwrap();
                assert!(matches!(extract(&file, &root.join("dir")), Err(Refusal(ArchiveErrorCode::Invalid, _))));
            }
        }
    }

    #[test]
    fn decodes_the_same_chinese_names() {
        let pairs = (0x80..=0xffu8).flat_map(|lead| (0..=0xffu8).map(move |next| vec![lead, next]));
        let longer = (0..1_587_600u32)
            .step_by(97)
            .map(|at| vec![(0x81 + at / 12_600) as u8, (0x30 + at / 1260 % 10) as u8, (0x81 + at / 10 % 126) as u8, (0x30 + at % 10) as u8]);
        let names: Vec<Option<String>> = pairs.chain(longer).map(|raw| chinese_name(&raw).map(Cow::into_owned)).collect();
        let vectors = tb_js::json::parse(include_str!("../../../vectors/state-zip.json")).unwrap();
        assert_eq!(tb_js::hash::sha256_hex(tb_js::json::stringify(&names)), vectors["chinese"].as_str().unwrap());
    }

    #[test]
    fn knows_the_names_windows_reserves() {
        for name in ["NUL.txt", "aux.c", "CONIN$", "COM¹.txt", "file.txt:stream", "con", "lpt9 .", "prn . ."] {
            assert!(is_windows_special(name), "{name}");
        }
        for name in ["console", "com", "com10", "nul_", "a.nul", "lpt0"] {
            assert!(!is_windows_special(name), "{name}");
        }
    }

    #[test]
    fn a_deflated_file_larger_than_the_initial_buffer_is_complete() {
        let text = "line of ordinary text\n".repeat(10_000);
        let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(text.as_bytes()).unwrap();
        let packed = encoder.finish().unwrap();
        let Ok(result) = inflate(&packed, text.len() as u64) else { panic!("valid DEFLATE stream refused") };
        assert_eq!(result.len(), text.len());
        assert_eq!(result, text.as_bytes());
    }

    #[test]
    fn refuses_more_entries_than_the_limit() {
        let mut data = Vec::new();
        for index in 0..=MAX_ENTRIES {
            let name = format!("{index:05}/");
            let mut header = [0u8; CENTRAL_HEADER];
            header[..4].copy_from_slice(&CENTRAL_MARK.to_le_bytes());
            header[28] = name.len() as u8;
            data.extend(header);
            data.extend(name.bytes());
        }
        let mut end = [0u8; END_HEADER];
        end[..4].copy_from_slice(&END_MARK.to_le_bytes());
        end[8..10].copy_from_slice(&(MAX_ENTRIES as u16 + 1).to_le_bytes());
        data.extend(end);
        assert!(matches!(read_entries(&data), Err(Refusal(ArchiveErrorCode::Limit, _))));
        let root = crate::testing::temp("zip-limit");
        let archive = root.join("a.zip");
        std::fs::write(&archive, data).unwrap();
        crate::testing::local(async {
            let error = extract_zip_archive(&archive, &root.join("out")).await.unwrap_err();
            assert_eq!(error.code(), Some("limit"));
            assert!(!std::path::Path::new(&root.join("out")).exists());
            let wrapped = JsError::new("outer").with_cause(error);
            assert!(archive_read_error_message(&wrapped, "en-US").unwrap().contains("10,000 extracted entries"));
            assert!(archive_read_error_message(&wrapped, "").unwrap().contains("请拆分后发送"));
            assert!(archive_read_error_message(&wrapped, "ja").unwrap().contains("分割して送信"));
            assert_eq!(archive_read_error_message(&JsError::new("other"), "en"), None);
        });
    }
}
