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
//!
//! A part of each half is kept free for what has to work always, such as the login.
//! Entries of the kind "if there is room" stay in memory when the rest is full.

use std::collections::{BTreeMap, BTreeSet};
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
/// Bytes of entries that are only in memory. More are forgotten.
const MAX_UNSAVED: usize = 1 << 20;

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
pub struct Batch {
    changes: Vec<(String, Option<Vec<u8>>)>,
    /// Those that may stay in memory.
    optional: BTreeSet<String>,
}

impl Batch {
    pub fn put(&mut self, key: impl Into<String>, value: impl Into<Vec<u8>>) {
        self.changes.push((key.into(), Some(value.into())));
    }

    /// For what there can be too much of. If the store is full, a new entry is only in
    /// memory and gone after a restart; see [`Kv::unsaved`].
    pub fn put_if_room(&mut self, key: impl Into<String>, value: impl Into<Vec<u8>>) {
        let key = key.into();
        self.optional.insert(key.clone());
        self.put(key, value);
    }

    pub fn delete(&mut self, key: impl Into<String>) {
        self.changes.push((key.into(), None));
    }
}

pub struct Kv(Mutex<Inner>);

struct Inner {
    flash: Box<dyn Flash>,
    entries: BTreeMap<String, Vec<u8>>,
    /// Keys of the entries that are not in the flash.
    unsaved: BTreeSet<String>,
    /// Bytes that the others need in the log.
    live: usize,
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
            unsaved: BTreeSet::new(),
            live: 0,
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

    /// Look at these entries without copying them. The store is locked meanwhile.
    pub fn visit(&self, prefix: &str, mut look: impl FnMut(&str, &[u8])) {
        let inner = self.0.lock().unwrap();
        let entries = inner.entries.range(prefix.to_string()..);
        for (key, value) in entries.take_while(|(key, _)| key.starts_with(prefix)) {
            look(key, value);
        }
    }

    /// Store a batch. It is in the flash when this returns, except for what
    /// [`Batch::put_if_room`] says.
    pub fn write(&self, batch: Batch) -> Result<()> {
        self.0.lock().unwrap().apply(batch)
    }

    /// Forget everything, and erase it: it contains secrets.
    pub fn wipe(&self) -> Result<()> {
        let mut inner = self.0.lock().unwrap();
        inner.entries.clear();
        inner.unsaved.clear();
        inner.live = 0;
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

    /// How full the store is, in percent of what it can hold. Entries that are only put
    /// "if there is room" get up to [`Self::LIMIT`].
    pub fn percent(&self) -> usize {
        let inner = self.0.lock().unwrap();
        inner.live * 100 / inner.half_size()
    }

    /// The rest is for what has to work always, and so that the log does not move to
    /// the other half all the time: that takes more than half a minute.
    pub const LIMIT: usize = 75;

    /// How many entries are only in memory.
    pub fn unsaved(&self) -> usize {
        self.0.lock().unwrap().unsaved.len()
    }

    /// Write entries that are only in memory to the flash, now that there is room.
    pub fn save_rest(&self) -> Result<()> {
        let mut inner = self.0.lock().unwrap();
        let keys: Vec<String> = inner.unsaved.iter().cloned().collect();
        for keys in keys.chunks(32) {
            let mut batch = Batch::default();
            for key in keys {
                batch.put_if_room(key.clone(), inner.entries[key].clone());
            }
            inner.apply(batch)?;
        }
        Ok(())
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
                self.set(key, value, false);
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
        let mut changes: BTreeMap<String, Option<Vec<u8>>> = batch.changes.into_iter().collect();
        changes.retain(|key, value| {
            self.entries.get(key) != value.as_ref() || self.unsaved.contains(key)
        });
        // What is in the flash already stays there.
        let mut room = (self.half_size() / 100 * Kv::LIMIT).saturating_sub(self.live);
        let mut unsaved = BTreeSet::new();
        for (key, value) in &changes {
            let is_new = !self.entries.contains_key(key) || self.unsaved.contains(key);
            let may_wait = is_new && batch.optional.contains(key);
            if let Some(value) = value.as_ref().filter(|_| may_wait) {
                match room.checked_sub(size(key, value)) {
                    Some(rest) => room = rest,
                    None => _ = unsaved.insert(key.clone()),
                }
            }
        }
        // To remove what the flash never had changes nothing there.
        let to_flash = |key: &String, value: &Option<Vec<u8>>| {
            !unsaved.contains(key) && (value.is_some() || !self.unsaved.contains(key))
        };
        let to_write = changes.iter().filter(|(key, value)| to_flash(key, value));
        let content = encode(to_write.map(|(k, v)| (k.as_str(), v.as_deref())));
        let needed = RECORD_HEADER + content.len().next_multiple_of(4);
        let before: Vec<_> = changes
            .keys()
            .map(|key| {
                let value = self.entries.get(key).cloned();
                (key.clone(), value, self.unsaved.contains(key))
            })
            .collect();
        for (key, value) in changes {
            let is_unsaved = unsaved.contains(&key);
            self.set(key, value, is_unsaved);
        }
        if content.is_empty() {
            self.forget_unsaved();
            return Ok(());
        }
        let written = if self.damaged || self.end + needed > self.half_size() {
            self.compact()
        } else {
            self.append(&content)
        };
        if written.is_err() {
            for (key, value, is_unsaved) in before {
                self.set(key, value, is_unsaved);
            }
        }
        self.forget_unsaved();
        written
    }

    fn set(&mut self, key: String, value: Option<Vec<u8>>, is_unsaved: bool) {
        if !self.unsaved.remove(&key) {
            let old = self.entries.get(&key);
            self.live -= old.map_or(0, |old| size(&key, old));
        }
        match value {
            Some(value) => {
                if is_unsaved {
                    self.unsaved.insert(key.clone());
                } else {
                    self.live += size(&key, &value);
                }
                self.entries.insert(key, value);
            }
            None => _ = self.entries.remove(&key),
        }
    }

    /// Do not fill the memory. Which ones go is chance.
    fn forget_unsaved(&mut self) {
        let of = |key: &String| size(key, &self.entries[key]);
        let mut sum: usize = self.unsaved.iter().map(of).sum();
        while sum > MAX_UNSAVED {
            let Some(key) = self.unsaved.pop_first() else {
                return;
            };
            sum -= self.entries.remove(&key).map_or(0, |v| size(&key, &v));
        }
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
            if self.unsaved.contains(key) {
                continue;
            }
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

/// Of an entry in the log.
fn size(key: &str, value: &[u8]) -> usize {
    8 + key.len() + value.len()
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
    fn a_part_of_the_store_is_for_what_has_to_work() {
        let flash = MemoryFlash::new(16 * SECTOR);
        let kv = open(&flash);
        let put_optional = |kv: &Kv, i: u8| {
            let mut batch = Batch::default();
            batch.put_if_room(format!("key{i:03}"), [i; 1000]);
            kv.write(batch)
        };
        for i in 0..40 {
            put_optional(&kv, i).unwrap();
        }
        let kept = 40 - kv.unsaved();
        assert_eq!(kept, 8 * SECTOR / 100 * Kv::LIMIT / 1014);
        assert!(kv.percent() <= Kv::LIMIT);
        // The others still work, for longer than the rest of this half lasts, and those
        // that are only in memory are there as well.
        for i in 0..50 {
            put(&kv, "login", &[i; 2000]).unwrap();
        }
        assert_eq!(kv.get("key039").unwrap(), [39; 1000]);
        // One that is stored can change.
        let mut batch = Batch::default();
        batch.put_if_room("key000", [99; 1000]);
        batch.put_if_room("key039", [98; 1000]);
        kv.write(batch).unwrap();
        assert_eq!(kv.unsaved(), 40 - kept);

        let again = open(&flash.copy());
        assert_eq!(again.scan("key").len(), kept);
        assert_eq!(again.get("key000").unwrap(), [99; 1000]);
        assert_eq!(again.get("login").unwrap(), [49; 2000]);
        assert_eq!(again.percent(), kv.percent());

        // With room again they are stored.
        let mut batch = Batch::default();
        (0..20).for_each(|i| batch.delete(format!("key{i:03}")));
        // This one never was in the flash.
        batch.delete("key038");
        kv.write(batch).unwrap();
        kv.save_rest().unwrap();
        assert_eq!(kv.unsaved(), 0);
        let again = open(&flash);
        assert_eq!(again.scan("key").len(), 19);
        assert_eq!(again.get("key039").unwrap(), [98; 1000]);
        assert_eq!(again.percent(), kv.percent());
    }

    #[test]
    fn entries_in_memory_have_a_limit() {
        let kv = open(&MemoryFlash::new(16 * SECTOR));
        for i in 0..1200 {
            let mut batch = Batch::default();
            batch.put_if_room(format!("key{i}"), [1; 1000]);
            kv.write(batch).unwrap();
        }
        assert!(kv.unsaved() * 1014 <= MAX_UNSAVED && kv.unsaved() > 1000);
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
