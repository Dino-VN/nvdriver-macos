// SPDX-License-Identifier: MIT
//
// Clean-room Apple Darwin Bitcode Wrapper (0x0B17C0DE) and LLVM Bitstream
// container decoder.
//
// Format specification: https://llvm.org/docs/BitCodeFormat.html
// Verified against macOS 26.7 GPUCompiler.framework 32023 (AIR 2.8) output.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt;

pub const DARWIN_WRAPPER_MAGIC: u32 = 0x0B17_C0DE;
pub const BITCODE_MAGIC: [u8; 4] = [b'B', b'C', 0xC0, 0xDE];

// Standard LLVM Bitstream block IDs (BitCodeFormat.html / LLVMBitCodes.h).
pub const BLOCKINFO_BLOCK_ID: u32 = 0;
pub const MODULE_BLOCK_ID: u32 = 8;
pub const PARAMATTR_BLOCK_ID: u32 = 9;
pub const PARAMATTR_GROUP_BLOCK_ID: u32 = 10;
pub const CONSTANTS_BLOCK_ID: u32 = 11;
pub const FUNCTION_BLOCK_ID: u32 = 12;
pub const IDENTIFICATION_BLOCK_ID: u32 = 13;
pub const VALUE_SYMTAB_BLOCK_ID: u32 = 14;
pub const METADATA_BLOCK_ID: u32 = 15;
pub const METADATA_ATTACHMENT_ID: u32 = 16;
pub const TYPE_BLOCK_ID_NEW: u32 = 17;
pub const USELIST_BLOCK_ID: u32 = 18;
pub const MODULE_STRTAB_BLOCK_ID: u32 = 19;
pub const FUNCTION_SUMMARY_BLOCK_ID: u32 = 20;
pub const OPERAND_BUNDLE_TAGS_BLOCK_ID: u32 = 21;
pub const METADATA_KIND_BLOCK_ID: u32 = 22;
pub const STRTAB_BLOCK_ID: u32 = 23;
pub const FULL_LTO_GLOBALVAL_SUMMARY_BLOCK_ID: u32 = 24;
pub const SYMTAB_BLOCK_ID: u32 = 25;
pub const SYNC_SCOPE_NAMES_BLOCK_ID: u32 = 26;

const END_BLOCK: u64 = 0;
const ENTER_SUBBLOCK: u64 = 1;
const DEFINE_ABBREV: u64 = 2;
const UNABBREV_RECORD: u64 = 3;

const BLOCKINFO_CODE_SETBID: u32 = 1;

const CHAR6_TABLE: &[u8; 64] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

pub type Result<T> = std::result::Result<T, ParseError>;

pub fn err(msg: impl Into<String>) -> ParseError {
    ParseError(msg.into())
}

/// Unwrap an Apple/LLVM Darwin bitcode wrapper (`0x0B17C0DE`) if present,
/// returning the raw LLVM bitstream slice starting with `b"BC\xC0\xDE"`.
pub fn unwrap_bitcode(data: &[u8]) -> Result<&[u8]> {
    if data.len() < 4 {
        return Err(err("input too short (< 4 bytes)"));
    }
    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let payload = if magic == DARWIN_WRAPPER_MAGIC {
        if data.len() < 20 {
            return Err(err("Darwin bitcode wrapper truncated (< 20 bytes)"));
        }
        let offset = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        let size = u32::from_le_bytes([data[12], data[13], data[14], data[15]]) as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| err("Darwin bitcode wrapper offset+size overflow"))?;
        if end > data.len() {
            return Err(err(format!(
                "Darwin bitcode wrapper range {}..{} exceeds input size {}",
                offset,
                end,
                data.len()
            )));
        }
        &data[offset..end]
    } else {
        data
    };

    if payload.len() < 4 || payload[..4] != BITCODE_MAGIC {
        return Err(err(format!(
            "invalid LLVM bitcode magic: expected BC\\xC0\\xDE, got {:02x?}",
            &payload[..payload.len().min(4)]
        )));
    }
    Ok(payload)
}

/// Low-level LSB-first bitstream reader.
pub struct BitCursor<'a> {
    buf: &'a [u8],
    byte_pos: usize,
    bit_pos: u32, // 0..8
}

impl<'a> BitCursor<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    pub fn is_eof(&self) -> bool {
        self.byte_pos >= self.buf.len()
    }

    pub fn bit_offset(&self) -> usize {
        self.byte_pos * 8 + self.bit_pos as usize
    }

    pub fn read_bits(&mut self, mut width: u32) -> Result<u64> {
        if width == 0 {
            return Ok(0);
        }
        if width > 64 {
            return Err(err(format!("read_bits width {} > 64", width)));
        }
        let mut val: u64 = 0;
        let mut shift: u32 = 0;
        while width > 0 {
            if self.byte_pos >= self.buf.len() {
                return Err(err("unexpected EOF in bitstream"));
            }
            let avail = 8 - self.bit_pos;
            let take = width.min(avail);
            let mask = ((1u16 << take) - 1) as u8;
            let bits = (self.buf[self.byte_pos] >> self.bit_pos) & mask;
            val |= (bits as u64) << shift;
            self.bit_pos += take;
            if self.bit_pos == 8 {
                self.bit_pos = 0;
                self.byte_pos += 1;
            }
            shift += take;
            width -= take;
        }
        Ok(val)
    }

    pub fn read_vbr(&mut self, width: u32) -> Result<u64> {
        if !(2..=32).contains(&width) {
            return Err(err(format!("invalid VBR width {}", width)));
        }
        let cont = 1u64 << (width - 1);
        let mask = cont - 1;
        let mut val: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let piece = self.read_bits(width)?;
            if shift >= 64 {
                return Err(err("VBR64 overflow"));
            }
            val |= (piece & mask) << shift;
            if (piece & cont) == 0 {
                return Ok(val);
            }
            shift += width - 1;
        }
    }

    pub fn align32(&mut self) -> Result<()> {
        let rem = self.bit_offset() % 32;
        if rem != 0 {
            let _ = self.read_bits((32 - rem) as u32)?;
        }
        Ok(())
    }

    pub fn read_bytes_aligned(&mut self, count: usize) -> Result<Vec<u8>> {
        self.align32()?;
        let end = self
            .byte_pos
            .checked_add(count)
            .ok_or_else(|| err("blob size overflow"))?;
        if end > self.buf.len() {
            return Err(err("unexpected EOF reading blob"));
        }
        let out = self.buf[self.byte_pos..end].to_vec();
        self.byte_pos = end;
        self.align32()?;
        Ok(out)
    }
}

#[derive(Debug, Clone)]
enum AbbrevOp {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Array,
    Char6,
    Blob,
}

#[derive(Debug, Clone)]
pub struct Record {
    pub code: u32,
    pub ops: Vec<u64>,
    pub blob: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum BlockItem {
    Record(Record),
    SubBlock(Block),
}

#[derive(Debug, Clone)]
pub struct Block {
    pub id: u32,
    pub items: Vec<BlockItem>,
}

impl Block {
    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.items.iter().filter_map(|item| match item {
            BlockItem::Record(r) => Some(r),
            BlockItem::SubBlock(_) => None,
        })
    }

    pub fn subblocks(&self) -> impl Iterator<Item = &Block> {
        self.items.iter().filter_map(|item| match item {
            BlockItem::SubBlock(b) => Some(b),
            BlockItem::Record(_) => None,
        })
    }
}

fn decode_abbrev_op(cursor: &mut BitCursor<'_>) -> Result<AbbrevOp> {
    let is_lit = cursor.read_bits(1)?;
    if is_lit == 1 {
        return Ok(AbbrevOp::Literal(cursor.read_vbr(8)?));
    }
    let enc = cursor.read_bits(3)?;
    match enc {
        1 => Ok(AbbrevOp::Fixed(cursor.read_vbr(5)? as u32)),
        2 => Ok(AbbrevOp::Vbr(cursor.read_vbr(5)? as u32)),
        3 => Ok(AbbrevOp::Array),
        4 => Ok(AbbrevOp::Char6),
        5 => Ok(AbbrevOp::Blob),
        _ => Err(err(format!("unknown abbrev encoding {}", enc))),
    }
}

fn read_scalar_op(cursor: &mut BitCursor<'_>, op: &AbbrevOp) -> Result<u64> {
    match *op {
        AbbrevOp::Literal(v) => Ok(v),
        AbbrevOp::Fixed(w) => cursor.read_bits(w),
        AbbrevOp::Vbr(w) => cursor.read_vbr(w),
        AbbrevOp::Char6 => {
            let idx = cursor.read_bits(6)? as usize;
            Ok(CHAR6_TABLE[idx] as u64)
        }
        AbbrevOp::Array | AbbrevOp::Blob => Err(err("non-scalar abbrev op in scalar position")),
    }
}

fn read_abbrev_record(cursor: &mut BitCursor<'_>, abbrev: &[AbbrevOp]) -> Result<Record> {
    if abbrev.is_empty() {
        return Err(err("empty abbreviation"));
    }
    let mut vals = Vec::new();
    let mut blob: Option<Vec<u8>> = None;
    let mut i = 0;
    while i < abbrev.len() {
        match abbrev[i] {
            AbbrevOp::Array => {
                if i + 1 >= abbrev.len() {
                    return Err(err("Array abbrev op missing element operand"));
                }
                let count = cursor.read_vbr(6)? as usize;
                let elem_op = &abbrev[i + 1];
                vals.reserve(count);
                for _ in 0..count {
                    vals.push(read_scalar_op(cursor, elem_op)?);
                }
                i += 2;
            }
            AbbrevOp::Blob => {
                let count = cursor.read_vbr(6)? as usize;
                blob = Some(cursor.read_bytes_aligned(count)?);
                i += 1;
            }
            _ => {
                vals.push(read_scalar_op(cursor, &abbrev[i])?);
                i += 1;
            }
        }
    }
    if vals.is_empty() {
        return Err(err("abbreviated record produced no record code"));
    }
    let code = vals[0] as u32;
    let ops = vals[1..].to_vec();
    Ok(Record { code, ops, blob })
}

fn parse_block_contents(
    cursor: &mut BitCursor<'_>,
    block_id: u32,
    abbrev_width: u32,
    is_top_level: bool,
    blockinfo: &mut HashMap<u32, Vec<Vec<AbbrevOp>>>,
) -> Result<Vec<BlockItem>> {
    let mut abbrevs: Vec<Vec<AbbrevOp>> = blockinfo.get(&block_id).cloned().unwrap_or_default();
    let mut items = Vec::new();
    let mut current_bi_block: Option<u32> = None;

    while !cursor.is_eof() {
        let code = cursor.read_bits(abbrev_width)?;
        match code {
            END_BLOCK => {
                cursor.align32()?;
                return Ok(items);
            }
            ENTER_SUBBLOCK => {
                let sub_id = cursor.read_vbr(8)? as u32;
                let new_aw = cursor.read_vbr(4)? as u32;
                cursor.align32()?;
                let _word_len = cursor.read_bits(32)?;
                let sub_items = parse_block_contents(cursor, sub_id, new_aw, false, blockinfo)?;
                if sub_id != BLOCKINFO_BLOCK_ID {
                    items.push(BlockItem::SubBlock(Block {
                        id: sub_id,
                        items: sub_items,
                    }));
                }
            }
            DEFINE_ABBREV => {
                let num_ops = cursor.read_vbr(5)? as usize;
                let mut ops = Vec::with_capacity(num_ops);
                for _ in 0..num_ops {
                    ops.push(decode_abbrev_op(cursor)?);
                }
                if block_id == BLOCKINFO_BLOCK_ID {
                    let target = current_bi_block
                        .ok_or_else(|| err("DEFINE_ABBREV in BLOCKINFO before SETBID"))?;
                    blockinfo.entry(target).or_default().push(ops);
                } else {
                    abbrevs.push(ops);
                }
            }
            UNABBREV_RECORD => {
                let rec_code = cursor.read_vbr(6)? as u32;
                let num_ops = cursor.read_vbr(6)? as usize;
                let mut ops = Vec::with_capacity(num_ops);
                for _ in 0..num_ops {
                    ops.push(cursor.read_vbr(6)?);
                }
                if block_id == BLOCKINFO_BLOCK_ID {
                    if rec_code == BLOCKINFO_CODE_SETBID && !ops.is_empty() {
                        current_bi_block = Some(ops[0] as u32);
                    }
                } else {
                    items.push(BlockItem::Record(Record {
                        code: rec_code,
                        ops,
                        blob: None,
                    }));
                }
            }
            abbrev_id => {
                let idx = (abbrev_id - 4) as usize;
                let abbrev = abbrevs.get(idx).ok_or_else(|| {
                    err(format!(
                        "invalid abbrev id {} in block {} (have {})",
                        abbrev_id,
                        block_id,
                        abbrevs.len()
                    ))
                })?;
                let rec = read_abbrev_record(cursor, abbrev)?;
                if block_id == BLOCKINFO_BLOCK_ID {
                    if rec.code == BLOCKINFO_CODE_SETBID && !rec.ops.is_empty() {
                        current_bi_block = Some(rec.ops[0] as u32);
                    }
                } else {
                    items.push(BlockItem::Record(rec));
                }
            }
        }
    }

    if is_top_level {
        Ok(items)
    } else {
        Err(err(format!("unterminated block {}", block_id)))
    }
}

/// Parse an entire LLVM bitstream (with optional Darwin `0x0B17C0DE` wrapper)
/// into top-level blocks.
pub fn parse_bitstream(data: &[u8]) -> Result<Vec<Block>> {
    let payload = unwrap_bitcode(data)?;
    let mut cursor = BitCursor::new(&payload[4..]);
    let mut blockinfo: HashMap<u32, Vec<Vec<AbbrevOp>>> = HashMap::new();
    let items = parse_block_contents(&mut cursor, u32::MAX, 2, true, &mut blockinfo)?;
    let mut blocks = Vec::new();
    for item in items {
        if let BlockItem::SubBlock(b) = item {
            blocks.push(b);
        }
    }
    Ok(blocks)
}

/// Decode LLVM signed-rotated VBR integer (used in CONSTANTS_BLOCK CST_CODE_INTEGER).
pub fn decode_signed_vbr(v: u64) -> i64 {
    if (v & 1) == 0 {
        (v >> 1) as i64
    } else if v == 1 {
        i64::MIN
    } else {
        -((v >> 1) as i64)
    }
}
