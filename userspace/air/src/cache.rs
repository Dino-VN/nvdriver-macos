// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, lzhoang2801. All rights reserved.
// Adapted from lzhoang2801/NVDriver, src/userspace/nvair2nir/src/nvair_cache.cpp.
// See docs/AIR-CFG-CACHE.md for the BSD-3-Clause conditions and disclaimer.

//! Thread-safe SASS cache. Only point it at a trusted directory. The digest
//! detects damage but does not authenticate executable shader code.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

// Independent of the reference's native DiskHeader ABI. Change KEY_VERSION
// when generated code changes, MAGIC when the little-endian encoding changes.
const KEY_VERSION: &[u8] = b"nvd-air-sass-v1";
const MAGIC: &[u8; 8] = b"NVDAIR\0\x01";
const MAX_SECTION: usize = 64 * 1024 * 1024;
const MAX_FILE: u64 = (3 * MAX_SECTION + 1024) as u64;

// Stage numbers and compiler fields follow userspace/air/include/nvd_air_compiler.h
// and AirKernel::stage in ir.rs. No C struct padding or pointers are serialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum Stage {
    Compute = 0,
    Vertex = 1,
    Fragment = 2,
}

#[derive(Clone, Debug, Default)]
pub struct CompileOptions<'a> {
    pub sm_version: u32,
    pub chipset: u16,
    pub workgroup_size: [u32; 3],
    pub want_nak_asm: bool,
    pub dump_nir: bool,
    pub threadgroup_lengths: &'a [u32],
    /// Canonical bytes for any additional codegen inputs, including function
    /// constants, linked functions, pipeline state and backend revision.
    pub specialization: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct CacheKey {
    digest: [u8; 32],
    stage: Stage,
    sm_version: u32,
}

impl CacheKey {
    pub fn new(bitcode: &[u8], entry: &str, stage: Stage, opts: &CompileOptions<'_>) -> Self {
        Self::from_hash(sha256(bitcode), entry, stage, opts)
    }

    /// Reuse the bitcode SHA-256 when compiling several entries or variants.
    pub fn from_hash(
        content: [u8; 32],
        entry: &str,
        stage: Stage,
        opts: &CompileOptions<'_>,
    ) -> Self {
        let mut key = KEY_VERSION.to_vec();
        key.extend(content);
        key.extend(sha256(entry.as_bytes()));
        key.push(stage as u8);
        key.extend(opts.sm_version.to_le_bytes());
        key.extend(opts.chipset.to_le_bytes());
        for n in opts.workgroup_size {
            key.extend(n.to_le_bytes());
        }
        key.extend([opts.want_nak_asm as u8, opts.dump_nir as u8]);
        key.extend((opts.threadgroup_lengths.len() as u64).to_le_bytes());
        for n in opts.threadgroup_lengths {
            key.extend(n.to_le_bytes());
        }
        key.extend(sha256(opts.specialization));
        Self {
            digest: sha256(&key),
            stage,
            sm_version: opts.sm_version,
        }
    }

    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    fn path(&self, dir: &Path) -> PathBuf {
        use std::fmt::Write;
        let mut name = String::with_capacity(71);
        for byte in self.digest {
            write!(&mut name, "{byte:02x}").unwrap();
        }
        name.push_str(".nvsass");
        dir.join(name)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShaderMetadata {
    pub num_instrs: u32,
    pub num_gprs: u32,
    pub smem_bytes: u32,
    pub num_barriers: u32,
    pub workgroup_size: [u32; 3],
    pub buffer_binding_mask: u32,
    pub samples_texture_0: bool,
    pub scratch_bytes: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheRecord {
    pub stage: Stage,
    pub sm_version: u32,
    pub metadata: ShaderMetadata,
    /// nvd_air_graphics_result_t::header, absent for compute.
    pub graphics_header: Option<[u32; 32]>,
    pub sass: Vec<u8>,
    pub rodata: Vec<u8>,
    pub nak_asm: Option<String>,
}

impl CacheRecord {
    fn valid_for(&self, key: CacheKey) -> bool {
        self.stage == key.stage
            && self.sm_version == key.sm_version
            && self.graphics_header.is_some() == (self.stage != Stage::Compute)
            && (1..=MAX_SECTION).contains(&self.sass.len())
            && self.rodata.len() <= MAX_SECTION
            && self.nak_asm.as_ref().is_none_or(|s| s.len() <= MAX_SECTION)
    }

    /// Portable record encoding shared by explicit archives and disk lookups.
    pub fn encode(&self, key: CacheKey) -> io::Result<Vec<u8>> {
        if !self.valid_for(key) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SASS cache record",
            ));
        }
        let mut out = MAGIC.to_vec();
        out.extend(key.digest);
        out.push(self.stage as u8);
        let m = &self.metadata;
        for word in [
            self.sm_version,
            m.num_instrs,
            m.num_gprs,
            m.smem_bytes,
            m.num_barriers,
            m.workgroup_size[0],
            m.workgroup_size[1],
            m.workgroup_size[2],
            m.buffer_binding_mask,
            m.scratch_bytes,
        ] {
            out.extend(word.to_le_bytes());
        }
        out.push(m.samples_texture_0 as u8);
        if let Some(header) = self.graphics_header {
            for word in header {
                out.extend(word.to_le_bytes());
            }
        }
        out.extend((self.sass.len() as u32).to_le_bytes());
        out.extend((self.rodata.len() as u32).to_le_bytes());
        let asm_len = self.nak_asm.as_ref().map_or(u32::MAX, |s| s.len() as u32);
        out.extend(asm_len.to_le_bytes());
        out.extend_from_slice(&self.sass);
        out.extend_from_slice(&self.rodata);
        if let Some(asm) = &self.nak_asm {
            out.extend_from_slice(asm.as_bytes());
        }
        out.extend(sha256(&out));
        Ok(out)
    }

    /// A stale, truncated, mismatched or damaged record is a cache miss.
    pub fn decode(key: CacheKey, bytes: &[u8]) -> Option<Self> {
        if bytes.len() as u64 > MAX_FILE {
            return None;
        }
        let (mut input, digest) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
        input = input.strip_prefix(MAGIC)?.strip_prefix(&key.digest)?;
        if digest != sha256(&bytes[..bytes.len() - 32]) || byte(&mut input)? != key.stage as u8 {
            return None;
        }
        let sm_version = word(&mut input)?;
        if sm_version != key.sm_version {
            return None;
        }
        let metadata = ShaderMetadata {
            num_instrs: word(&mut input)?,
            num_gprs: word(&mut input)?,
            smem_bytes: word(&mut input)?,
            num_barriers: word(&mut input)?,
            workgroup_size: [word(&mut input)?, word(&mut input)?, word(&mut input)?],
            buffer_binding_mask: word(&mut input)?,
            scratch_bytes: word(&mut input)?,
            samples_texture_0: match byte(&mut input)? {
                0 => false,
                1 => true,
                _ => return None,
            },
        };
        let graphics_header = if key.stage == Stage::Compute {
            None
        } else {
            let mut header = [0; 32];
            for slot in &mut header {
                *slot = word(&mut input)?;
            }
            Some(header)
        };
        let code_len = word(&mut input)? as usize;
        let data_len = word(&mut input)? as usize;
        let asm_len = word(&mut input)?;
        if !(1..=MAX_SECTION).contains(&code_len) || data_len > MAX_SECTION {
            return None;
        }
        let (sass, input) = input.split_at_checked(code_len)?;
        let (rodata, asm) = input.split_at_checked(data_len)?;
        let nak_asm = match asm_len {
            u32::MAX if asm.is_empty() => None,
            n if n as usize == asm.len() && asm.len() <= MAX_SECTION => {
                Some(std::str::from_utf8(asm).ok()?.to_owned())
            }
            _ => return None,
        };
        Some(Self {
            stage: key.stage,
            sm_version,
            metadata,
            graphics_header,
            sass: sass.to_vec(),
            rodata: rodata.to_vec(),
            nak_asm,
        })
    }
}

fn byte(input: &mut &[u8]) -> Option<u8> {
    input.split_off_first().copied()
}

fn word(input: &mut &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(input.split_off(..4)?.try_into().ok()?))
}

#[derive(Debug, Default)]
pub struct ShaderCache {
    memory: RwLock<HashMap<CacheKey, Arc<CacheRecord>>>,
    directory: Option<PathBuf>,
}

impl ShaderCache {
    /// The default cache is memory-only. Disk directories are created lazily.
    pub fn with_disk(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: Some(directory.into()),
            ..Self::default()
        }
    }

    pub fn get(&self, key: CacheKey) -> io::Result<Option<Arc<CacheRecord>>> {
        if let Some(record) = self.memory.read().unwrap().get(&key) {
            return Ok(Some(Arc::clone(record)));
        }
        let Some(dir) = &self.directory else {
            return Ok(None);
        };
        let file = match File::open(key.path(dir)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() > MAX_FILE {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
        let Some(record) = CacheRecord::decode(key, &bytes) else {
            return Ok(None);
        };
        // A newer insertion may have won while the disk read was in flight.
        let mut memory = self.memory.write().unwrap();
        Ok(Some(Arc::clone(
            memory.entry(key).or_insert_with(|| Arc::new(record)),
        )))
    }

    /// Valid records stay in memory even if persistence fails. Only the final
    /// rename and map update are serialized, keeping bulk I/O off the lock.
    pub fn insert(&self, key: CacheKey, record: CacheRecord) -> io::Result<()> {
        if !record.valid_for(key) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SASS cache record",
            ));
        }
        let pending = self.directory.as_ref().map(|dir| -> io::Result<_> {
            let path = key.path(dir);
            let bytes = record.encode(key)?;
            fs::create_dir_all(dir)?;
            let tmp = write_temporary(&path, &bytes)?;
            Ok((tmp, path))
        });
        let mut memory = self.memory.write().unwrap();
        memory.insert(key, Arc::new(record));
        if let Some(result) = pending {
            let (tmp, path) = result?;
            if let Err(e) = fs::rename(&tmp, path) {
                let _ = fs::remove_file(tmp);
                return Err(e);
            }
        }
        Ok(())
    }
}

fn write_temporary(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        let mut file = match File::create_new(&tmp) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = file.write_all(bytes) {
            drop(file);
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        return Ok(tmp);
    }
}

// FIPS 180-4 §6.2, one-shot equivalent of nvair_cache.cpp's Sha256Ctx.
// Process the input in place and use at most two stack blocks for padding.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let (blocks, rem) = bytes.as_chunks::<64>();
    let mut pad = [0u8; 128];
    let size = if rem.len() < 56 { 64 } else { 128 };
    pad[..rem.len()].copy_from_slice(rem);
    pad[rem.len()] = 0x80;
    pad[size - 8..size].copy_from_slice(&(bytes.len() as u64).wrapping_mul(8).to_be_bytes());

    for block in blocks.iter().chain(pad[..size].as_chunks::<64>().0) {
        let mut w = [0u32; 64];
        for (dst, chunk) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *dst = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let x = w[i - 15];
            let y = w[i - 2];
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (k, word) in K.into_iter().zip(w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(choose)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut hash = [0; 32];
    for (dst, word) in hash.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        dst.copy_from_slice(&word.to_be_bytes());
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(stage: Stage) -> CacheKey {
        CacheKey::new(
            b"bitcode",
            "main",
            stage,
            &CompileOptions {
                sm_version: 75,
                ..Default::default()
            },
        )
    }

    fn record(stage: Stage) -> CacheRecord {
        CacheRecord {
            stage,
            sm_version: 75,
            metadata: ShaderMetadata {
                num_instrs: 2,
                num_gprs: 18,
                smem_bytes: 512,
                num_barriers: 2,
                workgroup_size: [64, 1, 1],
                buffer_binding_mask: 5,
                samples_texture_0: true,
                scratch_bytes: 16,
            },
            graphics_header: (stage != Stage::Compute).then(|| std::array::from_fn(|i| i as u32)),
            sass: vec![0xa5; 32],
            rodata: vec![1, 2, 3],
            nak_asm: Some("test".into()),
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "nvd-air-cache-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sha256_known_answers() {
        for (bytes, expected) in [
            (
                &b""[..],
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                &[b'a'; 64],
                "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            ),
        ] {
            let digest = sha256(bytes);
            for (i, byte) in digest.iter().enumerate() {
                assert_eq!(format!("{byte:02x}"), &expected[2 * i..2 * i + 2]);
            }
        }
    }

    #[test]
    fn all_compile_inputs_affect_identity() {
        let opts = CompileOptions {
            sm_version: 75,
            ..Default::default()
        };
        let base = key(Stage::Compute);
        assert_eq!(
            base,
            CacheKey::from_hash(sha256(b"bitcode"), "main", Stage::Compute, &opts)
        );
        for other in [
            CacheKey::new(b"bitcodem", "ain", Stage::Compute, &opts),
            CacheKey::new(b"bitcode", "main2", Stage::Compute, &opts),
            CacheKey::new(b"other", "main", Stage::Compute, &opts),
            key(Stage::Fragment),
        ] {
            assert_ne!(other.digest(), base.digest());
        }
        for variant in [
            CompileOptions {
                sm_version: 80,
                ..opts
            },
            CompileOptions { chipset: 1, ..opts },
            CompileOptions {
                workgroup_size: [32, 1, 1],
                ..opts
            },
            CompileOptions {
                want_nak_asm: true,
                ..opts
            },
            CompileOptions {
                dump_nir: true,
                ..opts
            },
            CompileOptions {
                threadgroup_lengths: &[0, 512],
                ..opts
            },
            CompileOptions {
                specialization: b"constant",
                ..opts
            },
        ] {
            assert_ne!(
                CacheKey::new(b"bitcode", "main", Stage::Compute, &variant).digest(),
                base.digest()
            );
        }
    }

    #[test]
    fn memory_cache_shares_records_and_rejects_invalid_entries() {
        let cache = ShaderCache::default();
        let k = key(Stage::Vertex);
        assert!(cache.get(k).unwrap().is_none());
        cache.insert(k, record(Stage::Vertex)).unwrap();
        let a = cache.get(k).unwrap().unwrap();
        let b = cache.get(k).unwrap().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        let mut bad = record(Stage::Vertex);
        bad.graphics_header = None;
        assert!(cache.insert(k, bad).is_err());
        let mut bad = record(Stage::Vertex);
        bad.sass.clear();
        assert!(cache.insert(k, bad).is_err());
        assert!(cache.insert(k, record(Stage::Fragment)).is_err());
        assert_eq!(*cache.get(k).unwrap().unwrap(), *a);
    }

    #[test]
    fn disk_roundtrip_and_memory_promotion() {
        let dir = TempDir::new();
        let path = dir.0.join("nested");
        for stage in [Stage::Compute, Stage::Vertex, Stage::Fragment] {
            let k = key(stage);
            let mut r = record(stage);
            if stage == Stage::Compute {
                r.rodata.clear();
                r.nak_asm = None;
            } else if stage == Stage::Vertex {
                r.nak_asm = Some(String::new());
            }
            ShaderCache::with_disk(&path).insert(k, r.clone()).unwrap();
            let cold = ShaderCache::with_disk(&path);
            assert_eq!(*cold.get(k).unwrap().unwrap(), r);
            fs::remove_file(k.path(&path)).unwrap();
            assert_eq!(*cold.get(k).unwrap().unwrap(), r);
        }
    }

    #[test]
    fn corrupt_records_are_misses() {
        let k = key(Stage::Compute);
        let bytes = record(Stage::Compute).encode(k).unwrap();
        assert!(CacheRecord::decode(key(Stage::Fragment), &bytes).is_none());
        for len in 0..bytes.len() {
            assert!(CacheRecord::decode(k, &bytes[..len]).is_none());
        }
        let mut damaged = bytes.clone();
        damaged[0] ^= 1;
        assert!(CacheRecord::decode(k, &damaged).is_none());
        let mut damaged = bytes.clone();
        damaged[bytes.len() - 33] ^= 1;
        let dir = TempDir::new();
        fs::write(k.path(&dir.0), damaged).unwrap();
        assert!(ShaderCache::with_disk(&dir.0).get(k).unwrap().is_none());

        // Even with a valid checksum, reject a lying section length.
        let mut invalid = bytes[..bytes.len() - 32].to_vec();
        let length_pos = MAGIC.len() + 32 + 1 + 10 * 4 + 1;
        invalid[length_pos..length_pos + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        invalid.extend(sha256(&invalid));
        assert!(CacheRecord::decode(k, &invalid).is_none());
    }

    #[test]
    fn failed_disk_store_retains_memory_entry() {
        let dir = TempDir::new();
        let path = dir.0.join("file");
        File::create(&path).unwrap();
        let cache = ShaderCache::with_disk(path);
        let k = key(Stage::Compute);
        let r = record(Stage::Compute);
        assert!(cache.insert(k, r.clone()).is_err());
        assert_eq!(*cache.get(k).unwrap().unwrap(), r);
    }

    #[test]
    fn concurrent_replacements_publish_complete_records() {
        let dir = TempDir::new();
        let cache = ShaderCache::with_disk(&dir.0);
        let k = key(Stage::Fragment);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let cache = &cache;
                let path = &dir.0;
                scope.spawn(move || {
                    let mut r = record(Stage::Fragment);
                    r.sass.fill(i);
                    cache.insert(k, r).unwrap();
                    let cold = ShaderCache::with_disk(path);
                    let r = cold.get(k).unwrap().unwrap();
                    assert!(r.sass.iter().all(|&b| b == r.sass[0]));
                });
            }
        });
        assert_eq!(
            cache.get(k).unwrap(),
            ShaderCache::with_disk(&dir.0).get(k).unwrap()
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}
