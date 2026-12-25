//! Key-value store in raw flash, for the encryption keys and the Matrix session.
//!
//! All entries are in memory; the flash holds a log of the changes. A batch of
//! changes is one record with a checksum, so after a power cut it is there
//! completely or not at all.
//!
//! The area has two halves. When the log fills its half, the current entries are
//! written to the other one, and its header last: until then the old half counts.
//! Sectors are erased right before they are used, because erasing a whole half
//! would take many seconds.

use std::collections::BTreeMap;
use std::sync::Mutex;

pub const SECTOR: usize = 4096;
const MAGIC: u32 = u32::from_le_bytes(*b"P4KV");
/// Magic, generation, checksum of both.
const HEADER: usize = 12;
/// Length and checksum of the content.
const RECORD_HEADER: usize = 8;
const DELETED: u32 = u32::MAX;
/// Size of the records that a compaction writes.
const COMPACT_RECORD: usize = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "storage: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

type Result<T> = std::result::Result<T, StoreError>;

/// Flash memory: erasing sets whole sectors to 0xFF, writing only clears bits.
pub trait Flash: Send {
    fn size(&self) -> usize;
    fn read(&self, offset: usize, to: &mut [u8]) -> Result<()>;
    fn write(&mut self, offset: usize, data: &[u8]) -> Result<()>;
    /// `offset` and `len` are multiples of [`SECTOR`].
    fn erase(&mut self, offset: usize, len: usize) -> Result<()>;
}

/// Changes that belong together.
#[derive(Debug, Default)]
pub struct Batch(Vec<(String, Option<Vec<u8>>)>);

impl Batch {
    pub fn put(&mut self, key: impl Into<String>, value: impl Into<Vec<u8>>) {
        self.0.push((key.into(), Some(value.into())));
    }

    pub fn delete(&mut self, key: impl Into<String>) {
        self.0.push((key.into(), None));
    }
}

pub struct Kv(Mutex<Inner>);

struct Inner {
    flash: Box<dyn Flash>,
    entries: BTreeMap<String, Vec<u8>>,
    /// Which half the log is in, 0 or 1.
    half: usize,
    generation: u32,
    /// Where the next record goes, from the start of the half.
    end: usize,
    /// The half is erased from `end` up to here.
    erased: usize,
    /// A write failed, so the flash after `end` is in an unknown state.
    damaged: bool,
}

impl Kv {
    /// Open the store; an area without one becomes an empty store.
    pub fn open(flash: Box<dyn Flash>) -> Result<Self> {
        let mut inner = Inner {
            flash,
            entries: BTreeMap::new(),
            half: 0,
            generation: 0,
            end: HEADER,
            erased: 0,
            damaged: false,
        };
        let newest = [0, 1]
            .into_iter()
            .filter_map(|half| Some((inner.read_header(half)?, half)))
            .max();
        match newest {
            Some((generation, half)) => {
                inner.generation = generation;
                inner.half = half;
                inner.replay()?;
            }
            None => inner.compact()?,
        }
        Ok(Self(Mutex::new(inner)))
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.0.lock().unwrap().entries.get(key).cloned()
    }

    /// Entries whose key starts with `prefix`, in the order of their keys.
    pub fn scan(&self, prefix: &str) -> Vec<(String, Vec<u8>)> {
        let inner = self.0.lock().unwrap();
        inner
            .entries
            .range(prefix.to_string()..)
            .take_while(|(key, _)| key.starts_with(prefix))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// Store a batch. It is in the flash when this returns.
    pub fn write(&self, batch: Batch) -> Result<()> {
        self.0.lock().unwrap().apply(batch)
    }

    /// Forget everything, and erase it: it contains secrets.
    pub fn wipe(&self) -> Result<()> {
        let mut inner = self.0.lock().unwrap();
        inner.entries.clear();
        // First an empty store that counts, and its half last: at no time a power cut
        // may bring older entries back.
        inner.compact()?;
        // Erasing 8 MB takes most of a minute, reading them less than a second, and
        // most of it was never written.
        let size = inner.half_size();
        let mut block = vec![0; 16 * SECTOR];
        for half in [inner.half ^ 1, inner.half] {
            for start in (0..size).step_by(16 * SECTOR) {
                let len = block.len().min(size - start);
                inner.flash.read(half * size + start, &mut block[..len])?;
                if block[..len].iter().any(|b| *b != 0xFF) {
                    inner.flash.erase(half * size + start, len)?;
                }
            }
        }
        inner.generation = 0;
        inner.compact()
    }

    /// Bytes used by the entries.
    pub fn used(&self) -> usize {
        let inner = self.0.lock().unwrap();
        inner.entries.iter().map(|(k, v)| k.len() + v.len()).sum()
    }
}

impl Inner {
    fn half_size(&self) -> usize {
        self.flash.size() / 2 / SECTOR * SECTOR
    }

    fn read(&self, half: usize, offset: usize, len: usize) -> Result<Vec<u8>> {
        let mut data = vec![0; len];
        self.flash
            .read(half * self.half_size() + offset, &mut data)?;
        Ok(data)
    }

    fn read_header(&self, half: usize) -> Option<u32> {
        let header = self.read(half, 0, HEADER).ok()?;
        let valid = word(&header, 0) == MAGIC && word(&header, 8) == crc32fast::hash(&header[..8]);
        valid.then(|| word(&header, 4))
    }

    /// The generation is part of it, so that records of an earlier use of the same
    /// half never count.
    fn checksum(generation: u32, content: &[u8]) -> u32 {
        let mut hasher = crc32fast::Hasher::new_with_initial(generation);
        hasher.update(content);
        hasher.finalize()
    }

    fn replay(&mut self) -> Result<()> {
        let half_size = self.half_size();
        while self.end + RECORD_HEADER <= half_size {
            let header = self.read(self.half, self.end, RECORD_HEADER)?;
            let len = word(&header, 0) as usize;
            if len == 0 || len > half_size - self.end - RECORD_HEADER {
                break;
            }
            let content = self.read(self.half, self.end + RECORD_HEADER, len)?;
            if Self::checksum(self.generation, &content) != word(&header, 4) {
                break;
            }
            for (key, value) in decode(&content)? {
                match value {
                    Some(value) => self.entries.insert(key, value),
                    None => self.entries.remove(&key),
                };
            }
            self.end += RECORD_HEADER + len.next_multiple_of(4);
        }
        self.erased = self.end.next_multiple_of(SECTOR);
        // The rest of a write that a power cut ended is in the way.
        let rest = self.read(self.half, self.end, self.erased - self.end)?;
        if rest.iter().any(|b| *b != 0xFF) {
            self.compact()?;
        }
        Ok(())
    }

    fn apply(&mut self, batch: Batch) -> Result<()> {
        // Many callers save what has not changed.
        let mut changes: BTreeMap<String, Option<Vec<u8>>> = batch.0.into_iter().collect();
        changes.retain(|key, value| self.entries.get(key) != value.as_ref());
        if changes.is_empty() {
            return Ok(());
        }
        let content = encode(changes.iter().map(|(k, v)| (k.as_str(), v.as_deref())));
        let needed = RECORD_HEADER + content.len().next_multiple_of(4);
        let before: Vec<_> = changes
            .keys()
            .map(|key| (key.clone(), self.entries.get(key).cloned()))
            .collect();
        for (key, value) in changes {
            set(&mut self.entries, key, value);
        }
        let written = if self.damaged || self.end + needed > self.half_size() {
            self.compact()
        } else {
            self.append(&content)
        };
        if written.is_err() {
            for (key, value) in before {
                set(&mut self.entries, key, value);
            }
        }
        written
    }

    fn append(&mut self, content: &[u8]) -> Result<()> {
        let mut record = Vec::with_capacity(RECORD_HEADER + content.len() + 3);
        record.extend((content.len() as u32).to_le_bytes());
        record.extend(Self::checksum(self.generation, content).to_le_bytes());
        record.extend(content);
        record.resize(record.len().next_multiple_of(4), 0xFF);

        let end = self.end + record.len();
        if end > self.half_size() {
            return Err(StoreError("full".into()));
        }
        let start = self.half * self.half_size();
        self.damaged = true;
        if end > self.erased {
            let to = end.next_multiple_of(SECTOR);
            self.flash.erase(start + self.erased, to - self.erased)?;
            self.erased = to;
        }
        self.flash.write(start + self.end, &record)?;
        self.damaged = false;
        self.end = end;
        Ok(())
    }

    /// Write the current entries to the other half.
    fn compact(&mut self) -> Result<()> {
        let old = (self.half, self.generation, self.end, self.erased);
        let result = self.compact_to_other_half();
        if result.is_err() {
            // The old half still counts, but its end may be damaged.
            (self.half, self.generation, self.end, self.erased) = old;
            self.damaged = true;
        }
        result
    }

    fn compact_to_other_half(&mut self) -> Result<()> {
        self.half ^= 1;
        self.generation += 1;
        self.end = HEADER;
        self.erased = SECTOR;
        let start = self.half * self.half_size();
        self.flash.erase(start, SECTOR)?;

        let entries = std::mem::take(&mut self.entries);
        let result = self.write_all(&entries);
        self.entries = entries;
        result?;

        let mut header = Vec::with_capacity(HEADER);
        header.extend(MAGIC.to_le_bytes());
        header.extend(self.generation.to_le_bytes());
        header.extend(crc32fast::hash(&header).to_le_bytes());
        self.flash.write(start, &header)?;
        self.damaged = false;
        Ok(())
    }

    fn write_all(&mut self, entries: &BTreeMap<String, Vec<u8>>) -> Result<()> {
        let mut record: Vec<(&str, Option<&[u8]>)> = Vec::new();
        let mut size = 0;
        for (key, value) in entries {
            size += key.len() + value.len();
            record.push((key, Some(value)));
            if size > COMPACT_RECORD {
                self.append(&encode(record.drain(..)))?;
                size = 0;
            }
        }
        if !record.is_empty() {
            self.append(&encode(record.drain(..)))?;
        }
        Ok(())
    }
}

fn set(entries: &mut BTreeMap<String, Vec<u8>>, key: String, value: Option<Vec<u8>>) {
    match value {
        Some(value) => entries.insert(key, value),
        None => entries.remove(&key),
    };
}

fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

/// Per change: length of the key, length of the value or [`DELETED`], both.
fn encode<'a>(changes: impl Iterator<Item = (&'a str, Option<&'a [u8]>)>) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in changes {
        out.extend((key.len() as u32).to_le_bytes());
        out.extend(value.map_or(DELETED, |v| v.len() as u32).to_le_bytes());
        out.extend(key.as_bytes());
        out.extend(value.unwrap_or_default());
    }
    out
}

fn decode(mut data: &[u8]) -> Result<Vec<(String, Option<Vec<u8>>)>> {
    let mut changes = Vec::new();
    while !data.is_empty() {
        let bad = || StoreError("bad record".into());
        let (lengths, rest) = data.split_at_checked(8).ok_or_else(bad)?;
        let (key, rest) = rest
            .split_at_checked(word(lengths, 0) as usize)
            .ok_or_else(bad)?;
        let key = String::from_utf8(key.to_vec()).map_err(|_| bad())?;
        data = rest;
        let value = match word(lengths, 4) {
            DELETED => None,
            len => {
                let (value, rest) = data.split_at_checked(len as usize).ok_or_else(bad)?;
                data = rest;
                Some(value.to_vec())
            }
        };
        changes.push((key, value));
    }
    Ok(changes)
}

/// Flash in memory, for tests on the PC.
#[derive(Clone)]
pub struct MemoryFlash {
    data: std::sync::Arc<Mutex<Vec<u8>>>,
    /// Bytes that can still be written or erased before the power goes.
    budget: std::sync::Arc<Mutex<Option<usize>>>,
}

impl MemoryFlash {
    pub fn new(size: usize) -> Self {
        Self {
            data: std::sync::Arc::new(Mutex::new(vec![0xFF; size])),
            budget: Default::default(),
        }
    }

    /// Cut the power after this many bytes; `None` turns it on again.
    pub fn cut_power_after(&self, bytes: Option<usize>) {
        *self.budget.lock().unwrap() = bytes;
    }

    /// What a power cut at this moment leaves behind. Whoever still writes to this
    /// flash does not change the copy.
    pub fn copy(&self) -> Self {
        Self {
            data: std::sync::Arc::new(Mutex::new(self.data.lock().unwrap().clone())),
            budget: Default::default(),
        }
    }

    /// How many of `len` bytes still make it.
    fn spend(&self, len: usize) -> usize {
        match &mut *self.budget.lock().unwrap() {
            None => len,
            Some(left) => {
                let done = len.min(*left);
                *left -= done;
                done
            }
        }
    }
}

impl Flash for MemoryFlash {
    fn size(&self) -> usize {
        self.data.lock().unwrap().len()
    }

    fn read(&self, offset: usize, to: &mut [u8]) -> Result<()> {
        to.copy_from_slice(&self.data.lock().unwrap()[offset..offset + to.len()]);
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<()> {
        let done = self.spend(data.len());
        let mut flash = self.data.lock().unwrap();
        for (to, from) in flash[offset..].iter_mut().zip(&data[..done]) {
            assert_eq!(*to & from, *from, "written without erasing at {offset}");
            *to &= from;
        }
        if done < data.len() {
            return Err(StoreError("power cut".into()));
        }
        Ok(())
    }

    fn erase(&mut self, offset: usize, len: usize) -> Result<()> {
        assert_eq!((offset % SECTOR, len % SECTOR), (0, 0));
        let done = self.spend(len);
        self.data.lock().unwrap()[offset..offset + done].fill(0xFF);
        if done < len {
            return Err(StoreError("power cut".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(kv: &Kv, key: &str, value: &[u8]) -> Result<()> {
        let mut batch = Batch::default();
        batch.put(key, value);
        kv.write(batch)
    }

    fn open(flash: &MemoryFlash) -> Kv {
        Kv::open(Box::new(flash.clone())).unwrap()
    }

    #[test]
    fn entries_survive_a_restart() {
        let flash = MemoryFlash::new(16 * SECTOR);
        let kv = open(&flash);
        put(&kv, "a/1", b"one").unwrap();
        put(&kv, "a/2", b"").unwrap();
        put(&kv, "b/1", &[0xFF; 5000]).unwrap();
        let mut batch = Batch::default();
        batch.delete("a/1");
        batch.put("a/3", "three");
        kv.write(batch).unwrap();

        let kv = open(&flash);
        assert_eq!(kv.get("a/1"), None);
        assert_eq!(kv.get("a/2").unwrap(), b"");
        assert_eq!(kv.get("b/1").unwrap(), [0xFF; 5000]);
        let keys: Vec<String> = kv.scan("a/").into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["a/2", "a/3"]);
    }

    #[test]
    fn the_log_moves_between_the_halves() {
        let flash = MemoryFlash::new(8 * SECTOR);
        let mut kv = open(&flash);
        for i in 0..500_u32 {
            put(&kv, &format!("key{}", i % 7), &[i as u8; 700]).unwrap();
            if i % 50 == 0 {
                kv = open(&flash);
            }
        }
        for i in 493..500_u32 {
            assert_eq!(kv.get(&format!("key{}", i % 7)).unwrap(), [i as u8; 700]);
        }
    }

    #[test]
    fn unchanged_values_are_not_written() {
        let flash = MemoryFlash::new(8 * SECTOR);
        let kv = open(&flash);
        put(&kv, "a", b"same").unwrap();
        flash.cut_power_after(Some(0));
        put(&kv, "a", b"same").unwrap();
        assert!(put(&kv, "a", b"other").is_err());
        assert_eq!(kv.get("a").unwrap(), b"same");
    }

    #[test]
    fn a_full_store_says_so_and_keeps_its_content() {
        let flash = MemoryFlash::new(8 * SECTOR);
        let kv = open(&flash);
        put(&kv, "a", b"important").unwrap();
        assert!(put(&kv, "big", &[1; 5 * SECTOR]).is_err());
        assert_eq!(kv.get("big"), None);
        put(&kv, "b", b"still works").unwrap();
        let kv = open(&flash);
        assert_eq!(kv.get("a").unwrap(), b"important");
        assert_eq!(kv.get("b").unwrap(), b"still works");
    }

    #[test]
    fn wiping_leaves_no_secret_behind() {
        let flash = MemoryFlash::new(8 * SECTOR);
        let kv = open(&flash);
        put(&kv, "a", b"SECRET").unwrap();
        kv.wipe().unwrap();
        assert_eq!(kv.get("a"), None);
        let data = flash.data.lock().unwrap().clone();
        assert!(!data.windows(6).any(|w| w == b"SECRET"));
        put(&open(&flash), "b", b"x").unwrap();
    }

    /// Otherwise a login from before would be back, with keys that must not be used
    /// again.
    #[test]
    fn a_power_cut_while_wiping_brings_nothing_old_back() {
        let size = 8 * SECTOR;
        for cut in (0..2 * size).step_by(SECTOR / 2) {
            let flash = MemoryFlash::new(size);
            let kv = open(&flash);
            // Enough to have been in both halves.
            for i in 0..30 {
                put(&kv, "login", &[i; 1000]).unwrap();
            }
            flash.cut_power_after(Some(cut));
            let wiped = kv.wipe().is_ok();
            flash.cut_power_after(None);
            let login = open(&flash).get("login");
            assert!(
                login.is_none() || !wiped && login == Some(vec![29; 1000]),
                "cut at {cut}: {:?}",
                login.map(|l| l[0])
            );
        }
    }

    /// Cut the power at every possible byte of a series of writes, including the
    /// moves between the halves. Afterwards each write is there completely or not
    /// at all, and never one that came after a missing one.
    #[test]
    fn a_power_cut_loses_at_most_the_write_it_hits() {
        const WRITES: u32 = 40;
        let write = |kv: &Kv, i: u32| {
            let mut batch = Batch::default();
            batch.put("count", i.to_le_bytes());
            batch.put(format!("item{}", i % 3), vec![i as u8; 900]);
            kv.write(batch)
        };
        let mut cut = 0;
        loop {
            let flash = MemoryFlash::new(4 * SECTOR);
            let kv = open(&flash);
            flash.cut_power_after(Some(cut));
            let done = (1..=WRITES).take_while(|i| write(&kv, *i).is_ok()).count() as u32;
            flash.cut_power_after(None);

            let kv = open(&flash);
            let count = kv
                .get("count")
                .map_or(0, |v| u32::from_le_bytes(v.try_into().unwrap()));
            assert!(
                count == done || count == done + 1,
                "cut at {cut}: {done} writes reported, {count} found"
            );
            for i in count.saturating_sub(2).max(1)..=count {
                assert_eq!(
                    kv.get(&format!("item{}", i % 3)).unwrap(),
                    vec![i as u8; 900]
                );
            }
            // And it goes on from there.
            write(&kv, count + 1).unwrap();
            assert_eq!(
                open(&flash).get("count").unwrap(),
                (count + 1).to_le_bytes()
            );
            if done == WRITES {
                break;
            }
            cut += 1;
        }
        assert!(cut > 60_000, "the test went through several moves");
    }
}
