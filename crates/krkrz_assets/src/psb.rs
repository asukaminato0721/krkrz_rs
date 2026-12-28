//! PSB structured data. Format reference: GARbro ArcPSB.cs; see notices.
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Value {
    Null,
    Bool(bool),
    Integer(i64),
    Real(f64),
    String(String),
    List(Vec<Value>),
    Object(BTreeMap<String, Value>),
    Resource {
        resource_index: u32,
        offset: usize,
        length: usize,
    },
}
#[derive(Debug, Serialize)]
pub struct Document {
    pub version: u16,
    pub root: Value,
}
#[derive(Clone, Copy)]
struct IntArray<'a> {
    bytes: &'a [u8],
    elem: usize,
}
impl<'a> IntArray<'a> {
    fn len(self) -> usize {
        self.bytes.len() / self.elem
    }
    fn is_empty(self) -> bool {
        self.bytes.is_empty()
    }
    fn get(self, index: usize) -> Option<u32> {
        let start = index.checked_mul(self.elem)?;
        let chunk = self.bytes.get(start..start + self.elem)?;
        let mut buf = [0u8; 4];
        buf[..self.elem].copy_from_slice(chunk);
        Some(u32::from_le_bytes(buf))
    }
    fn iter(self) -> impl Iterator<Item = u32> + 'a {
        self.bytes.chunks_exact(self.elem).map(move |chunk| {
            let mut buf = [0u8; 4];
            buf[..self.elem].copy_from_slice(chunk);
            u32::from_le_bytes(buf)
        })
    }
}
struct Parser<'a> {
    data: &'a [u8],
    names: BTreeMap<u32, String>,
    strings: IntArray<'a>,
    strings_data: usize,
    chunk_offsets: IntArray<'a>,
    chunk_lengths: IntArray<'a>,
    chunk_data: usize,
    remaining: usize,
    output_bytes: usize,
    active: Vec<usize>,
}
fn slice(data: &[u8], offset: usize, length: usize) -> Result<&[u8]> {
    data.get(offset..offset.checked_add(length).context("PSB offset overflow")?)
        .context("PSB offset outside data")
}
fn uint(data: &[u8], offset: usize, width: usize) -> Result<u64> {
    ensure!(width <= 8, "invalid PSB integer width");
    let mut bytes = [0; 8];
    bytes[..width].copy_from_slice(slice(data, offset, width)?);
    Ok(u64::from_le_bytes(bytes))
}
fn array(data: &[u8], offset: usize) -> Result<(IntArray<'_>, usize)> {
    let width = usize::from(*data.get(offset).context("missing PSB array")?)
        .checked_sub(12)
        .context("invalid PSB array type")?;
    ensure!((1..=4).contains(&width), "invalid PSB array count width");
    let count = usize::try_from(uint(data, offset + 1, width)?)?;
    ensure!(count <= 1_000_000, "PSB array too large");
    let elem = usize::from(
        *data
            .get(offset + 1 + width)
            .context("missing PSB element type")?,
    )
    .checked_sub(12)
    .context("invalid PSB array element type")?;
    ensure!((1..=4).contains(&elem), "invalid PSB array element width");
    let start = offset + 2 + width;
    let bytes = slice(data, start, count * elem)?;
    Ok((IntArray { bytes, elem }, start + bytes.len()))
}
impl Document {
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(slice(data, 0, 4)? == b"PSB\0", "not a PSB container");
        let version = uint(data, 4, 2)? as u16;
        ensure!(
            (2..=4).contains(&version),
            "unsupported PSB version {version}"
        );
        slice(
            data,
            0,
            match version {
                2 => 40,
                3 => 44,
                _ => 56,
            },
        )?;
        ensure!(
            uint(data, 6, 2)? == 0,
            "encrypted PSB headers are unsupported"
        );
        let mut offsets = [0usize; 8];
        for (slot, i) in offsets.iter_mut().zip((8..40).step_by(4)) {
            let offset = uint(data, i, 4)? as usize;
            ensure!(
                offset >= 40 && offset <= data.len(),
                "invalid PSB header offsets"
            );
            *slot = offset;
        }
        let [
            _,
            names,
            strings,
            strings_data,
            chunk_offsets,
            chunk_lengths,
            chunk_data,
            root,
        ] = offsets;
        let metadata = &data[..chunk_data];
        let (bases, next) = array(metadata, names)?;
        let (parents, next) = array(metadata, next)?;
        ensure!(
            version != 2 || bases.len() == parents.len(),
            "PSB name table lengths disagree"
        );
        let mut map = BTreeMap::new();
        let mut name_bytes = 64usize << 20;
        if version >= 3 {
            let mut name = Vec::new();
            for (id, leaf) in array(metadata, next)?.0.iter().enumerate() {
                let mut node = leaf as usize;
                name.clear();
                while node != 0 {
                    ensure!(name.len() < 4096, "cyclic or excessive PSB name trie");
                    let parent =
                        parents.get(node).context("PSB name parent out of range")? as usize;
                    let base = bases.get(parent).context("PSB name base out of range")? as usize;
                    name.push(u8::try_from(
                        node.checked_sub(base).context("invalid PSB name edge")?,
                    )?);
                    node = parent;
                }
                name_bytes = name_bytes
                    .checked_sub(name.len())
                    .context("PSB name trie allocation budget exceeded")?;
                name.reverse();
                map.insert(id as u32, std::str::from_utf8(&name)?.to_owned());
            }
        } else if !bases.is_empty() {
            // Iterative DFS over v2 double-array trie reusing one prefix buffer.
            let mut seen = HashSet::new();
            let mut prefix = Vec::new();
            let mut stack = vec![(0usize, 0usize)];
            ensure!(seen.insert(0), "cyclic or excessive PSB name trie");
            while let Some((node, c)) = stack.last_mut() {
                if *c >= 256 {
                    stack.pop();
                    prefix.pop();
                } else {
                    let ch = *c;
                    *c += 1;
                    let base = bases
                        .get(*node)
                        .context("PSB name trie node out of range")?
                        as usize;
                    let index = base.checked_add(ch).context("PSB trie overflow")?;
                    if parents.get(index) == Some(*node as u32) {
                        if ch == 0 {
                            let id = bases.get(index).context("missing PSB name ID")?;
                            let name = std::str::from_utf8(&prefix)?.to_owned();
                            ensure!(map.insert(id, name).is_none(), "duplicate PSB name ID");
                        } else {
                            ensure!(
                                prefix.len() < 4096 && seen.insert(index),
                                "cyclic or excessive PSB name trie"
                            );
                            name_bytes = name_bytes
                                .checked_sub(prefix.len() + 1)
                                .context("PSB name trie allocation budget exceeded")?;
                            prefix.push(ch as u8);
                            stack.push((index, 0));
                        }
                    }
                }
            }
        }
        let mut parser = Parser {
            data: metadata,
            names: map,
            strings: array(metadata, strings)?.0,
            strings_data,
            chunk_offsets: array(metadata, chunk_offsets)?.0,
            chunk_lengths: array(metadata, chunk_lengths)?.0,
            chunk_data,
            remaining: 1_000_000,
            output_bytes: 256 << 20,
            active: Vec::new(),
        };
        ensure!(
            parser.chunk_offsets.len() == parser.chunk_lengths.len(),
            "PSB chunk table lengths disagree"
        );
        for (o, n) in parser.chunk_offsets.iter().zip(parser.chunk_lengths.iter()) {
            slice(data, chunk_data + o as usize, n as usize)?;
        }
        let root = parser.value(root, 0)?;
        Ok(Self { version, root })
    }
}
impl Parser<'_> {
    fn allocate(&mut self, bytes: usize) -> Result<()> {
        self.output_bytes = self
            .output_bytes
            .checked_sub(bytes)
            .context("PSB output allocation budget exceeded")?;
        Ok(())
    }
    fn value(&mut self, offset: usize, depth: usize) -> Result<Value> {
        ensure!(
            depth < 128 && self.remaining > 0,
            "PSB object budget exceeded"
        );
        self.remaining -= 1;
        let tag = *self
            .data
            .get(offset)
            .context("PSB value outside metadata")?;
        let result = match tag {
            1 => Value::Null,
            2 => Value::Bool(true),
            3 => Value::Bool(false),
            4 => Value::Integer(0),
            5..=12 => {
                let width = (tag - 4) as usize;
                let n = uint(self.data, offset + 1, width)?;
                // PSB integer payloads are signed, with the shortest sign-preserving width.
                let shift = (8 - width) * 8;
                Value::Integer(((n << shift) as i64) >> shift)
            }
            0x15..=0x18 => {
                let id = uint(self.data, offset + 1, (tag - 0x14) as usize)? as usize;
                let pos = self.strings_data
                    + self
                        .strings
                        .get(id)
                        .context("PSB string ID outside table")? as usize;
                let rest = self
                    .data
                    .get(pos..)
                    .context("PSB string outside metadata")?;
                let end = rest
                    .iter()
                    .position(|b| *b == 0)
                    .context("unterminated PSB string")?;
                self.allocate(end)?;
                Value::String(std::str::from_utf8(&rest[..end])?.to_owned())
            }
            0x19..=0x1c => {
                let id = uint(self.data, offset + 1, (tag - 0x18) as usize)? as usize;
                let o = self
                    .chunk_offsets
                    .get(id)
                    .context("PSB resource ID outside table")? as usize;
                let n = self
                    .chunk_lengths
                    .get(id)
                    .context("PSB resource length missing")? as usize;
                Value::Resource {
                    resource_index: id as u32,
                    offset: self.chunk_data + o,
                    length: n,
                }
            }
            0x1d => Value::Real(0.0),
            0x1e => Value::Real(f32::from_bits(uint(self.data, offset + 1, 4)? as u32) as f64),
            0x1f => Value::Real(f64::from_bits(uint(self.data, offset + 1, 8)?)),
            0x20 => {
                ensure!(!self.active.contains(&offset), "cyclic PSB value offset");
                self.active.push(offset);
                let (items, base) = array(self.data, offset + 1)?;
                self.allocate(
                    items
                        .len()
                        .checked_mul(std::mem::size_of::<Value>())
                        .context("PSB list allocation overflow")?,
                )?;
                let mut result = Vec::with_capacity(items.len());
                for item in items.iter() {
                    result.push(self.value(base + item as usize, depth + 1)?);
                }
                self.active.pop();
                Value::List(result)
            }
            0x21 => {
                ensure!(!self.active.contains(&offset), "cyclic PSB value offset");
                self.active.push(offset);
                let (keys, next) = array(self.data, offset + 1)?;
                let (values, base) = array(self.data, next)?;
                ensure!(
                    keys.len() == values.len(),
                    "PSB object keys and values disagree"
                );
                self.allocate(
                    keys.len()
                        .checked_mul(128)
                        .context("PSB object allocation overflow")?,
                )?;
                let mut result = BTreeMap::new();
                for (key, value) in keys.iter().zip(values.iter()) {
                    let name = self
                        .names
                        .get(&key)
                        .context("PSB object key missing from name table")?
                        .clone();
                    self.allocate(name.len())?;
                    let value = self.value(base + value as usize, depth + 1)?;
                    ensure!(
                        result.insert(name, value).is_none(),
                        "duplicate PSB object key"
                    );
                }
                self.active.pop();
                Value::Object(result)
            }
            _ => bail!("unsupported PSB type {tag:#x} at {offset:#x}"),
        };
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn minimal(value: &[u8]) -> Vec<u8> {
        let mut d = b"PSB\0\x02\0\0\0".to_vec();
        // Empty trie, string and resource tables, followed by one root value.
        for n in [40u32, 40, 46, 49, 49, 52, (55 + value.len()) as u32, 55] {
            d.extend(n.to_le_bytes());
        }
        for _ in 0..5 {
            d.extend([13, 0, 13]);
        }
        d.extend(value);
        d
    }
    #[test]
    fn scalars_and_lists() {
        assert_eq!(
            Document::parse(&minimal(&[5, 255])).unwrap().root,
            Value::Integer(-1)
        );
        let list = [32, 13, 2, 13, 0, 1, 2, 3];
        assert_eq!(
            Document::parse(&minimal(&list)).unwrap().root,
            Value::List(vec![Value::Bool(true), Value::Bool(false)])
        );
    }
    #[test]
    fn truncated_inputs_never_panic() {
        let d = minimal(&[4]);
        for n in 0..d.len() {
            assert!(Document::parse(&d[..n]).is_err());
        }
    }
}
