//! The message table, written by `bot-worker/vectors/locale.ts`.
//!
//! Layout, little-endian: `TBL1`, SHA-256 of the sources, `count`, the sizes
//! of the three text blocks, `count + 1` rows `[hash, key, en, ja]` sorted by
//! hash, then all keys, all English and all Japanese texts. A row holds where
//! its texts start; they end where the next row's begin. Keeping the languages
//! apart means a Bot only touches the pages of its own.

static DATA: &[u8] = include_bytes!("../data/host-messages.bin");

const HEAD: usize = 4 + 32 + 4 * 4;
const ROW: usize = 16;

pub struct Message {
    pub key: &'static str,
    pub en: &'static str,
    pub ja: &'static str,
}

fn number(at: usize) -> usize {
    DATA.get(at..at + 4).map_or(0, |bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
}

fn count() -> usize {
    number(36)
}

fn column(row: usize, column: usize) -> usize {
    number(HEAD + row * ROW + column * 4)
}

fn text(row: usize, field: usize) -> &'static str {
    let block: usize = HEAD + (count() + 1) * ROW + (1..field).map(|earlier| number(36 + earlier * 4)).sum::<usize>();
    DATA.get(block + column(row, field)..block + column(row + 1, field)).and_then(|bytes| std::str::from_utf8(bytes).ok()).unwrap_or("")
}

fn message(row: usize) -> Message {
    Message { key: text(row, 1), en: text(row, 2), ja: text(row, 3) }
}

/// FNV-1a
fn hash(key: &str) -> usize {
    key.bytes().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)) as usize
}

pub fn find(key: &str) -> Option<Message> {
    let wanted = hash(key);
    let (mut low, mut high) = (0, count());
    while low < high {
        let middle = (low + high) / 2;
        if column(middle, 0) < wanted { low = middle + 1 } else { high = middle }
    }
    (low..count()).take_while(|row| column(*row, 0) == wanted).find(|row| text(*row, 1) == key).map(message)
}

pub fn all() -> impl Iterator<Item = Message> {
    (0..count()).map(message)
}

pub fn source_digest() -> &'static [u8] {
    DATA.get(4..36).unwrap_or_default()
}
