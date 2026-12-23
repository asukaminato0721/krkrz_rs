use crate::{binary::Reader, cipher::Cipher};
use anyhow::{Context, Result, ensure};
use flate2::read::ZlibDecoder;
use krkrz_core::{Limits, storage_name};
use lru::LruCache;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const MAGIC: &[u8; 11] = b"XP3\r\n \n\x1a\x8b\x67\x01";

/// XP3 index and segment offsets are relative to this position in the file.
#[derive(Clone, Copy)]
struct ArchiveBase(u64);

impl ArchiveBase {
    fn absolute(self, relative: u64) -> Result<u64> {
        self.0.checked_add(relative).context("XP3 offset overflow")
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Segment {
    pub compressed: bool,
    pub offset: u64,
    pub size: u64,
    pub packed_size: u64,
}
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub encrypted: bool,
    pub size: u64,
    pub packed_size: u64,
    pub hash: u32,
    pub segments: Vec<Segment>,
    #[serde(skip)]
    segments_valid: bool,
}
/// Segment cache has a strict byte bound; reads never cache a whole archive.
struct SegmentStore {
    file: File,
    length: u64,
    limits: Limits,
    cache: LruCache<(u64, u64, u64), Arc<Vec<u8>>>,
    cache_bytes: usize,
}
pub struct Archive {
    pub path: PathBuf,
    pub entries: BTreeMap<String, Entry>,
    store: SegmentStore,
}
fn file_u64(file: &mut File) -> Result<u64> {
    let mut b = [0; 8];
    file.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}
fn range(offset: u64, size: u64, total: u64) -> Result<()> {
    ensure!(
        offset.checked_add(size).is_some_and(|end| end <= total),
        "range {offset:#x}+{size:#x} exceeds {total:#x}"
    );
    Ok(())
}
fn read_at_into(file: &mut File, offset: u64, buf: &mut [u8], total: u64) -> Result<()> {
    range(offset, buf.len() as u64, total)?;
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)?;
    Ok(())
}
fn read_at(file: &mut File, offset: u64, size: u64, total: u64) -> Result<Vec<u8>> {
    let mut bytes = vec![0; usize::try_from(size)?];
    read_at_into(file, offset, &mut bytes, total)?;
    Ok(bytes)
}
pub(crate) fn inflate(bytes: &[u8], size: u64, limit: u64) -> Result<Vec<u8>> {
    ensure!(
        size <= limit,
        "decompressed data exceeds limit ({size} > {limit})"
    );
    let mut decoder = ZlibDecoder::new(bytes);
    let hint = (size as usize)
        .min(bytes.len().saturating_mul(4))
        .min(16 << 20);
    let mut result = Vec::with_capacity(hint);
    (&mut decoder).take(size + 1).read_to_end(&mut result)?;
    ensure!(
        result.len() as u64 == size,
        "decompressed size mismatch: expected {size}, got {}",
        result.len()
    );
    ensure!(
        decoder.total_in() == bytes.len() as u64,
        "trailing compressed data"
    );
    Ok(result)
}
impl SegmentStore {
    fn read_encoded_range(&mut self, entry: &Entry, offset: u64, size: u64) -> Result<Vec<u8>> {
        ensure!(
            entry.segments_valid,
            "segment totals disagree with file sizes: {}",
            entry.name
        );
        range(offset, size, entry.size)?;
        let mut result = Vec::with_capacity(usize::try_from(size)?);
        let end = offset + size;
        let mut base = 0;
        for segment in &entry.segments {
            let segment_end = base + segment.size;
            if base < end && segment_end > offset {
                let start = offset.saturating_sub(base);
                let stop = (end - base).min(segment.size);
                if segment.compressed {
                    let bytes = self.segment(segment)?;
                    result.extend_from_slice(&bytes[start as usize..stop as usize]);
                } else {
                    let old_len = result.len();
                    let count = usize::try_from(stop - start)?;
                    result.resize(old_len + count, 0);
                    read_at_into(
                        &mut self.file,
                        segment.offset + start,
                        &mut result[old_len..],
                        self.length,
                    )?;
                }
            }
            base = segment_end;
        }
        ensure!(
            result.len() as u64 == size,
            "incomplete segmented read: {}",
            entry.name
        );
        Ok(result)
    }

    fn segment(&mut self, segment: &Segment) -> Result<Arc<Vec<u8>>> {
        let key = (segment.offset, segment.size, segment.packed_size);
        if let Some(bytes) = self.cache.get(&key) {
            return Ok(bytes.clone());
        }
        let packed = read_at(
            &mut self.file,
            segment.offset,
            segment.packed_size,
            self.length,
        )?;
        let bytes = Arc::new(inflate(&packed, segment.size, self.limits.file_bytes)?);
        if bytes.len() <= self.limits.cache_bytes {
            while self.cache_bytes + bytes.len() > self.limits.cache_bytes {
                if let Some((_, old)) = self.cache.pop_lru() {
                    self.cache_bytes -= old.len();
                }
            }
            self.cache_bytes += bytes.len();
            self.cache.put(key, bytes.clone());
        }
        Ok(bytes)
    }

    fn read_entry(
        &mut self,
        entry: &Entry,
        offset: u64,
        size: u64,
        cipher: Option<&Cipher>,
    ) -> Result<Vec<u8>> {
        range(offset, size, entry.size)?;
        if entry.encrypted && cipher.is_none() {
            // Repacked archives can retain the protected flag on plaintext.
            // Validate the complete entry, even for a partial read: a prefix
            // or a different entry's checksum cannot establish this one's state.
            let bytes = self.read_encoded_range(entry, 0, entry.size)?;
            ensure!(
                adler32(&bytes) == entry.hash,
                "{}: protected entry is not checksum-verified plaintext; requires a matching cipher profile or is damaged",
                entry.name
            );
            return Ok(if offset == 0 && size == entry.size {
                bytes
            } else {
                bytes[offset as usize..(offset + size) as usize].to_vec()
            });
        }
        let mut result = self.read_encoded_range(entry, offset, size)?;
        if entry.encrypted {
            cipher
                .context("missing XP3 cipher")?
                .apply(entry.hash, offset, &mut result);
        }
        Ok(result)
    }
}
impl Archive {
    /// Release decoded segments without closing the mounted archive.
    pub fn clear_cache(&mut self) {
        self.store.cache.clear();
        self.store.cache_bytes = 0;
    }

    pub fn open(path: impl AsRef<Path>, limits: Limits) -> Result<Self> {
        let path = path.as_ref();
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        Self::open_file(path, file, ArchiveBase(0), limits)
    }

    /// Read an appended archive without executing or extracting the EXE.
    /// Scan with bounded memory and validate candidates to skip signature literals.
    pub fn open_embedded(path: &Path, limits: Limits) -> Result<Option<Self>> {
        let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let length = file.metadata()?.len();
        let mut mz = [0u8; 2];
        if length < 2 || read_at_into(&mut file, 0, &mut mz, length).is_err() || &mz != b"MZ" {
            return Ok(None);
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut offset = 0;
        while offset + MAGIC.len() as u64 <= length {
            let size = (length - offset).min(buf.len() as u64) as usize;
            read_at_into(&mut file, offset, &mut buf[..size], length)?;
            for (position, window) in buf[..size].windows(MAGIC.len()).enumerate() {
                if window == MAGIC {
                    let base = ArchiveBase(offset + position as u64);
                    if let Ok(archive) = Self::open_file(path, file.try_clone()?, base, limits) {
                        return Ok(Some(archive));
                    }
                }
            }
            // Retain enough overlap for a signature across two scan blocks.
            offset += size as u64 - (MAGIC.len() as u64 - 1);
        }
        Ok(None)
    }

    fn open_file(path: &Path, mut file: File, base: ArchiveBase, limits: Limits) -> Result<Self> {
        let length = file.metadata()?.len();
        let mut magic = [0u8; 11];
        read_at_into(&mut file, base.0, &mut magic, length)?;
        ensure!(&magic == MAGIC, "{}: not an XP3 archive", path.display());
        let mut next = Some(base.absolute(file_u64(&mut file)?)?);
        let mut entries = BTreeMap::new();
        let mut seen = HashSet::new();
        let mut total_index = 0u64;
        let mut name_scratch = String::new();
        while let Some(offset) = next {
            ensure!(
                seen.len() < 1024 && seen.insert(offset),
                "cyclic or excessive XP3 index chain"
            );
            range(offset, 9, length)?;
            file.seek(SeekFrom::Start(offset))?;
            let mut flags = [0];
            file.read_exact(&mut flags)?;
            let flags = flags[0];
            ensure!(flags & !0x81 == 0, "unsupported XP3 index flags {flags:#x}");
            let packed = file_u64(&mut file)?;
            let unpacked = if flags & 1 != 0 {
                file_u64(&mut file)?
            } else {
                packed
            };
            total_index = total_index
                .checked_add(unpacked)
                .context("index size overflow")?;
            ensure!(
                total_index <= limits.index_bytes && packed <= limits.index_bytes,
                "XP3 index exceeds limit"
            );
            let start = file.stream_position()?;
            let bytes = read_at(&mut file, start, packed, length)?;
            let index = if flags & 1 != 0 {
                inflate(&bytes, unpacked, limits.index_bytes)?
            } else {
                bytes
            };
            let mut index = Reader::new(&index);
            while !index.done() {
                let (tag, data) = index.chunk()?;
                if &tag == b"File" {
                    let entry = parse_entry(data, base, length, limits, &mut name_scratch)
                        .with_context(|| format!("{} index {offset:#x}", path.display()))?;
                    ensure!(entries.len() < limits.entries, "too many XP3 entries");
                    ensure!(
                        !entries.contains_key(&entry.name),
                        "duplicate XP3 entry {}",
                        entry.name
                    );
                    entries.insert(entry.name.clone(), entry);
                }
            }
            next = if flags & 0x80 == 0 {
                None
            } else {
                Some(base.absolute(file_u64(&mut file)?)?)
            };
        }
        Ok(Self {
            path: path.to_owned(),
            entries,
            store: SegmentStore {
                file,
                length,
                limits,
                cache: LruCache::unbounded(),
                cache_bytes: 0,
            },
        })
    }
    pub(crate) fn read_normalized(
        &mut self,
        name: &str,
        cipher: Option<&Cipher>,
    ) -> Result<Vec<u8>> {
        let entry = self
            .entries
            .get(name)
            .with_context(|| format!("storage not found: {name}"))?;
        self.store.read_entry(entry, 0, entry.size, cipher)
    }
    pub fn read(&mut self, name: &str, cipher: Option<&Cipher>) -> Result<Vec<u8>> {
        let name = storage_name(name)?;
        self.read_normalized(&name, cipher)
    }
    pub fn read_range(
        &mut self,
        name: &str,
        offset: u64,
        size: u64,
        cipher: Option<&Cipher>,
    ) -> Result<Vec<u8>> {
        let name = storage_name(name)?;
        let entry = self
            .entries
            .get(&name)
            .with_context(|| format!("{}: missing {name}", self.path.display()))?;
        self.store.read_entry(entry, offset, size, cipher)
    }
    pub(crate) fn verify_normalized(
        &mut self,
        name: &str,
        cipher: Option<&Cipher>,
    ) -> Result<()> {
        let bytes = self.read_normalized(name, cipher)?;
        let entry = &self.entries[name];
        ensure!(
            adler32(&bytes) == entry.hash,
            "{}: Adler-32 mismatch (wrong profile or damaged data)",
            entry.name
        );
        Ok(())
    }
    pub fn verify(&mut self, name: &str, cipher: Option<&Cipher>) -> Result<()> {
        let name = storage_name(name)?;
        self.verify_normalized(&name, cipher)
    }
}
fn parse_entry(
    data: &[u8],
    base: ArchiveBase,
    length: u64,
    limits: Limits,
    name_scratch: &mut String,
) -> Result<Entry> {
    let mut r = Reader::new(data);
    let (mut info, mut segments, mut hash) = (None, None, None);
    while !r.done() {
        let (tag, data) = r.chunk()?;
        let mut c = Reader::new(data);
        match &tag {
            b"info" => {
                ensure!(info.is_none(), "duplicate info chunk");
                let flags = c.u32()?;
                ensure!(
                    flags & !0x80000000 == 0,
                    "unsupported XP3 file flags {flags:#x}"
                );
                let size = c.u64()?;
                let packed = c.u64()?;
                ensure!(
                    size <= limits.file_bytes && packed <= limits.file_bytes,
                    "XP3 file exceeds limit"
                );
                let count = c.u16()? as usize;
                name_scratch.clear();
                for ch in char::decode_utf16(
                    c.take(count * 2)?
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| u16::from_le_bytes(*b)),
                ) {
                    name_scratch.push(ch?);
                }
                let name = storage_name(name_scratch)?;
                info = Some((name, flags != 0, size, packed));
            }
            b"segm" => {
                ensure!(
                    segments.is_none() && data.len().is_multiple_of(28),
                    "invalid segment table"
                );
                let mut list = Vec::with_capacity(data.len() / 28);
                while !c.done() {
                    let flags = c.u32()?;
                    ensure!(flags <= 1, "unsupported segment flags {flags:#x}");
                    let s = Segment {
                        compressed: flags != 0,
                        offset: base.absolute(c.u64()?)?,
                        size: c.u64()?,
                        packed_size: c.u64()?,
                    };
                    range(s.offset, s.packed_size, length)?;
                    ensure!(
                        s.size <= limits.file_bytes && s.packed_size <= limits.file_bytes,
                        "segment exceeds limit"
                    );
                    ensure!(
                        s.compressed || s.size == s.packed_size,
                        "raw segment size mismatch"
                    );
                    list.push(s);
                }
                segments = Some(list);
            }
            b"adlr" => {
                ensure!(hash.is_none() && data.len() == 4, "invalid checksum chunk");
                hash = Some(c.u32()?);
            }
            _ => (),
        }
    }
    let (name, encrypted, size, packed_size) = info.context("missing info chunk")?;
    let segments: Vec<Segment> = segments.context("missing segment table")?;
    let sum = |packed: bool| -> Result<u64> {
        segments.iter().try_fold(0u64, |n, s| {
            n.checked_add(if packed { s.packed_size } else { s.size })
                .context("segment size overflow")
        })
    };
    let size_sum = sum(false)?;
    let packed_sum = sum(true)?;
    // Some protected archives include a deliberately inconsistent notice entry.
    // Catalog it like upstream; reject inconsistent sizes when it is read.
    ensure!(
        size_sum <= limits.file_bytes && packed_sum <= limits.file_bytes,
        "segment totals exceed limit"
    );
    Ok(Entry {
        name,
        encrypted,
        size,
        packed_size,
        hash: hash.context("missing checksum")?,
        segments,
        segments_valid: size_sum == size && packed_sum == packed_size,
    })
}
pub fn adler32(bytes: &[u8]) -> u32 {
    adler2::adler32_slice(bytes)
}
