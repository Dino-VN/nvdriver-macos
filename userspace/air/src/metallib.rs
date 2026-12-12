// SPDX-License-Identifier: BSD-3-Clause
// Rust port of lzhoang2801/NVDriver, src/userspace/nvair2nir/src/air_metallib.cpp.
//
// BSD 3-Clause License
//
// Copyright (c) 2026, lzhoang2801
// All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
//
// 1. Redistributions of source code must retain the above copyright notice, this
//    list of conditions and the following disclaimer.
//
// 2. Redistributions in binary form must reproduce the above copyright notice,
//    this list of conditions and the following disclaimer in the documentation
//    and/or other materials provided with the distribution.
//
// 3. Neither the name of the copyright holder nor the names of its
//    contributors may be used to endorse or promote products derived from
//    this software without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
// AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
// DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
// FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
// SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
// CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
// OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
// OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

//! Zero-copy access to AIR payloads in an Apple MTLB library.
//! Offsets and tag layouts follow air_metallib.cpp. A payload may still
//! contain a Darwin wrapper, which the AIR bitstream decoder accepts.

#![forbid(unsafe_code)]

use crate::bitstream::{err, unwrap_bitcode, Result};
use crate::metadata::Stage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetallibEntry<'a> {
    pub name: String,
    pub stage: Stage,
    pub sha256: [u8; 32],
    pub air_version: [u16; 2],
    pub language_version: [u16; 2],
    /// Absolute byte offset from the beginning of the library.
    pub bitcode_offset: usize,
    /// Exactly the MDSZ bytes at OFFT, including any wrapper and padding.
    pub bitcode: &'a [u8],
}

impl<'a> MetallibEntry<'a> {
    pub fn raw_bitcode(&self) -> Result<&'a [u8]> {
        unwrap_bitcode(self.bitcode)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metallib<'a> {
    pub entries: Vec<MetallibEntry<'a>>,
}

impl<'a> Metallib<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        let header = data.get(..88).ok_or_else(|| err("truncated MTLB header"))?;
        if &header[..4] != b"MTLB" {
            return Err(err("invalid metallib magic"));
        }
        let list_offset = read_size(&header[24..])?;
        let list_size = read_size(&header[32..])?;
        let base = read_size(&header[72..])?;
        let bitcode = section(data, base, read_size(&header[80..])?, "bitcode")?;

        // FunctionListSize excludes the count. Group sizes include their own u32.
        let mut list = data
            .get(list_offset..)
            .ok_or_else(|| err("invalid function list offset"))?;
        let count = u32::from_le_bytes(take(&mut list, "function count")?);
        let mut table = section(list, 0, list_size, "function list")?;
        let mut entries = Vec::new();
        for _ in 0..count {
            let size = u32::from_le_bytes(take(&mut table, "group size")?) as usize;
            let (group, rest) = size
                .checked_sub(4)
                .and_then(|n| table.split_at_checked(n))
                .ok_or_else(|| err("invalid metallib group size"))?;
            table = rest;
            if let Some(entry) = parse_group(group, bitcode, base)? {
                entries.push(entry);
            }
        }
        if entries.is_empty() {
            return Err(err("metallib contains no valid bitcode entries"));
        }
        Ok(Self { entries })
    }

    /// Zero-based index among entries with both OFFT and MDSZ.
    pub fn entry(&self, index: usize) -> Option<&MetallibEntry<'a>> {
        self.entries.get(index)
    }

    pub fn entry_by_name(&self, name: &str) -> Option<&MetallibEntry<'a>> {
        self.entries.iter().find(|entry| entry.name == name)
    }
}

fn section<'a>(bytes: &'a [u8], start: usize, size: usize, what: &str) -> Result<&'a [u8]> {
    bytes
        .get(start..)
        .and_then(|tail| tail.get(..size))
        .ok_or_else(|| err(format!("metallib {what} out of bounds")))
}

fn take<const N: usize>(bytes: &mut &[u8], what: &str) -> Result<[u8; N]> {
    let (field, rest) = bytes
        .split_first_chunk()
        .ok_or_else(|| err(format!("truncated metallib {what}")))?;
    *bytes = rest;
    Ok(*field)
}

fn read_size(mut bytes: &[u8]) -> Result<usize> {
    usize::try_from(u64::from_le_bytes(take(&mut bytes, "offset or size")?))
        .map_err(|_| err("metallib offset or size exceeds usize"))
}

fn parse_group<'a>(
    mut group: &[u8],
    section_bytes: &'a [u8],
    base: usize,
) -> Result<Option<MetallibEntry<'a>>> {
    let mut name = String::new();
    let mut stage = Stage::Unknown;
    let mut hash = None;
    let mut offset = None;
    let mut length = None;
    let mut air_version = [0; 2];
    let mut language_version = [0; 2];
    while !group.is_empty() {
        let tag = take::<4>(&mut group, "tag")?;
        if &tag == b"ENDT" {
            break;
        }
        let size = u16::from_le_bytes(take(&mut group, "tag header")?) as usize;
        let (mut payload, rest) = group
            .split_at_checked(size)
            .ok_or_else(|| err("truncated metallib tag payload"))?;
        group = rest;
        match &tag {
            b"NAME" => {
                name = String::from_utf8_lossy(payload)
                    .trim_end_matches('\0')
                    .to_owned();
            }
            b"TYPE" => {
                stage = match payload.first() {
                    Some(0) => Stage::Vertex,
                    Some(1) => Stage::Fragment,
                    Some(2) => Stage::Compute,
                    Some(7) => Stage::Mesh,
                    Some(8) => Stage::Object,
                    _ => Stage::Unknown,
                }
            }
            b"HASH" => hash = payload.first_chunk::<32>().copied(),
            b"MDSZ" => length = Some(read_size(payload)?),
            b"OFFT" => {
                // Public metadata, private metadata, then relative bitcode offset.
                take::<16>(&mut payload, "OFFT")?;
                offset = Some(read_size(payload)?);
            }
            b"VERS" if size >= 8 => {
                for component in air_version.iter_mut().chain(&mut language_version) {
                    *component = u16::from_le_bytes(take(&mut payload, "VERS")?);
                }
            }
            _ => {}
        }
    }
    let (Some(offset), Some(length)) = (offset, length) else {
        return Ok(None);
    };
    let bitcode = section(section_bytes, offset, length, "entry bitcode slice")?;
    Ok(Some(MetallibEntry {
        name,
        stage,
        sha256: hash.unwrap_or_else(|| crate::cache::sha256(bitcode)),
        air_version,
        language_version,
        bitcode_offset: base + offset,
        bitcode,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(id: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
        [id.as_slice(), &(bytes.len() as u16).to_le_bytes(), bytes].concat()
    }

    fn tags(name: &str, stage: u8, offset: u64, len: u64) -> Vec<u8> {
        let mut offt = [0xff; 24];
        offt[16..].copy_from_slice(&offset.to_le_bytes());
        [
            tag(b"NAME", name.as_bytes()),
            tag(b"TYPE", &[stage]),
            tag(b"OFFT", &offt),
            tag(b"MDSZ", &len.to_le_bytes()),
        ]
        .concat()
    }

    fn library(groups: &[Vec<u8>], payload: &[u8]) -> Vec<u8> {
        let mut data = vec![0; 88];
        data[..4].copy_from_slice(b"MTLB");
        data.extend((groups.len() as u32).to_le_bytes());
        for group in groups {
            data.extend(((group.len() + 4) as u32).to_le_bytes());
            data.extend(group);
        }
        let base = data.len() as u64;
        for (i, n) in [
            (24, 88),
            (32, base - 92),
            (72, base),
            (80, payload.len() as u64),
        ] {
            data[i..i + 8].copy_from_slice(&n.to_le_bytes());
        }
        data.extend(payload);
        data
    }

    #[test]
    fn multiple_entries_and_tags() {
        let mut first = tags("vs\0\0", 0, 0, 4);
        first.extend(tag(b"FUTR", b"ignore"));
        first.extend(tag(b"HASH", &[9; 32]));
        first.extend(tag(b"VERS", &[2, 0, 8, 0, 4, 0, 1, 0]));
        first.extend(b"ENDTpadding");
        let bytes = library(
            &[first, tag(b"NAME", b"skip"), tags("fs", 1, 4, 3)],
            b"BC\xc0\xdeabc",
        );
        let lib = Metallib::parse(&bytes).unwrap();
        assert_eq!(lib.entries.len(), 2);
        let vs = lib.entry_by_name("vs").unwrap();
        assert_eq!(vs, lib.entry(0).unwrap());
        assert_eq!(vs.stage, Stage::Vertex);
        assert_eq!(vs.air_version, [2, 8]);
        assert_eq!(vs.language_version, [4, 1]);
        assert_eq!(vs.sha256, [9; 32]);
        assert_eq!(vs.raw_bitcode().unwrap(), b"BC\xc0\xde");
        assert_eq!(vs.bitcode.as_ptr(), bytes[vs.bitcode_offset..].as_ptr());
        let fs = lib.entry(1).unwrap();
        assert_eq!(fs.stage, Stage::Fragment);
        assert_eq!(fs.bitcode, b"abc");
        assert!(fs.raw_bitcode().is_err());
        assert_eq!(
            fs.sha256,
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
        assert!(lib.entry(2).is_none() && lib.entry_by_name("missing").is_none());
    }

    #[test]
    fn wrapper_and_stage_numbers() {
        let mut wrapped = vec![0; 20];
        wrapped[..4].copy_from_slice(&crate::bitstream::DARWIN_WRAPPER_MAGIC.to_le_bytes());
        wrapped[8..12].copy_from_slice(&20u32.to_le_bytes());
        wrapped[12..16].copy_from_slice(&4u32.to_le_bytes());
        wrapped.extend(b"BC\xc0\xdepad");
        for (n, stage) in [
            (2, Stage::Compute),
            (7, Stage::Mesh),
            (8, Stage::Object),
            (9, Stage::Unknown),
        ] {
            let bytes = library(&[tags("main", n, 0, 27)], &wrapped);
            let lib = Metallib::parse(&bytes).unwrap();
            assert_eq!(lib.entries[0].stage, stage);
            assert_eq!(lib.entries[0].raw_bitcode().unwrap(), b"BC\xc0\xde");
        }
    }

    #[test]
    fn invalid_ranges_and_truncation() {
        let bytes = library(&[tags("k", 2, 0, 4)], b"test");
        for i in 0..bytes.len() {
            assert!(Metallib::parse(&bytes[..i]).is_err(), "prefix {i}");
        }
        for offset in [0, 24, 32, 72, 80, 88, 92] {
            let mut bad = bytes.clone();
            bad[offset..offset + 8].fill(0xff);
            assert!(Metallib::parse(&bad).is_err(), "offset {offset}");
        }
        for (off, len) in [(u64::MAX, 2), (1, u64::MAX), (1, 4), (5, 0)] {
            assert!(Metallib::parse(&library(&[tags("k", 2, off, len)], b"test")).is_err());
        }
    }

    #[test]
    fn rejects_malformed_groups_even_after_valid_entry() {
        for broken in [
            b"X".to_vec(),
            b"NAME".to_vec(),
            b"NAME\x02\0x".to_vec(),
            tag(b"OFFT", &[0; 23]),
            tag(b"MDSZ", &[0; 7]),
        ] {
            assert!(Metallib::parse(&library(&[tags("ok", 2, 0, 1), broken], b"a")).is_err());
        }
        for groups in [
            vec![],
            vec![tag(b"MDSZ", &[0; 8])],
            vec![tag(b"OFFT", &[0; 24])],
        ] {
            assert!(Metallib::parse(&library(&groups, b"")).is_err());
        }
    }

    #[test]
    #[ignore = "set NVD_METALLIB_FIXTURES to a colon-separated list of local libraries"]
    fn check_fixture_libraries() {
        let paths = std::env::var_os("NVD_METALLIB_FIXTURES").expect("fixture paths");
        let mut count = 0;
        for path in std::env::split_paths(&paths) {
            let bytes = std::fs::read(&path).unwrap();
            let lib = Metallib::parse(&bytes).unwrap();
            for (i, entry) in lib.entries.iter().enumerate() {
                assert_eq!(lib.entry(i), Some(entry));
                assert!(lib.entry_by_name(&entry.name).is_some());
                let md = crate::metadata::parse_air_metadata(entry.raw_bitcode().unwrap()).unwrap();
                assert!(
                    md.entries
                        .iter()
                        .any(|ep| ep.name == entry.name && ep.stage == entry.stage),
                    "{} entry {i} disagrees with AIR",
                    path.display()
                );
                count += 1;
            }
        }
        assert!(count > 0);
        println!("Matched {count} MTLB entries to AIR by name and stage");
    }
}
