//! Minimal, pure-Rust GGUF BERT embedding engine for `bge-small-en-v1.5`.
//!
//! Runs embeddings directly in-process with zero child processes, zero TCP
//! ports, and zero external runtime dependencies.

use std::{collections::HashMap, fs, path::Path};

use crate::{
    embedding_service::normalize_embedding,
    errors::{AppError, AppResult},
};

const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const DEFAULT_ALIGNMENT: usize = 32;
const WORD_START_PREFIX: char = '\u{2581}'; // '▁'

const GGML_TYPE_F32: u32 = 0;
const GGML_TYPE_F16: u32 = 1;
const GGML_TYPE_Q4_0: u32 = 2;
const GGML_TYPE_Q5_0: u32 = 6;
const GGML_TYPE_Q8_0: u32 = 8;
const GGML_TYPE_Q4_K: u32 = 12;
const GGML_TYPE_Q6_K: u32 = 14;

const POOLING_MEAN: i64 = 1;
const POOLING_CLS: i64 = 2;

const MAX_GGUF_STRING_BYTES: usize = 64 * 1024 * 1024;
const MAX_GGUF_TENSORS: u64 = 100_000;
const MAX_GGUF_KV_COUNT: u64 = 100_000;
const MAX_GGUF_ARRAY_COUNT: u64 = 1_000_000;
const MAX_WORDPIECE_CHARS: usize = 200;

#[derive(Debug, Clone)]
struct TensorInfo {
    dims: Vec<usize>,
    ggml_type: u32,
    byte_start: usize,
    byte_end: usize,
}

impl TensorInfo {
    fn row_elems(&self) -> usize {
        self.dims.first().copied().unwrap_or(0)
    }

    fn n_rows(&self) -> usize {
        if self.dims.len() <= 1 {
            1
        } else {
            self.dims[1..].iter().copied().product()
        }
    }
}

#[derive(Debug, Clone)]
struct LayerTensors {
    attn_q_w: TensorInfo,
    attn_q_b: TensorInfo,
    attn_k_w: TensorInfo,
    attn_k_b: TensorInfo,
    attn_v_w: TensorInfo,
    attn_v_b: TensorInfo,
    attn_out_w: TensorInfo,
    attn_out_b: TensorInfo,
    attn_out_norm_w: TensorInfo,
    attn_out_norm_b: TensorInfo,
    ffn_up_w: TensorInfo,
    ffn_up_b: TensorInfo,
    ffn_down_w: TensorInfo,
    ffn_down_b: TensorInfo,
    layer_out_norm_w: TensorInfo,
    layer_out_norm_b: TensorInfo,
}

/// Self-contained in-process BERT encoder loaded from a GGUF file.
pub struct BertEmbedder {
    data: Vec<u8>,
    n_layer: usize,
    n_embd: usize,
    n_ff: usize,
    n_head: usize,
    head_dim: usize,
    max_ctx: usize,
    layer_norm_eps: f64,
    pooling_type: i64,
    vocab: HashMap<String, usize>,
    cls_token_id: usize,
    sep_token_id: usize,
    unk_token_id: usize,
    token_embd: TensorInfo,
    position_embd: TensorInfo,
    token_types: TensorInfo,
    token_embd_norm_w: TensorInfo,
    token_embd_norm_b: TensorInfo,
    layers: Vec<LayerTensors>,
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn read_bytes(&mut self, len: usize) -> AppResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| AppError::Runtime("GGUF offset overflow".to_string()))?;
        if end > self.bytes.len() {
            return Err(AppError::Runtime("truncated GGUF file".to_string()));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> AppResult<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> AppResult<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> AppResult<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> AppResult<i32> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> AppResult<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i64(&mut self) -> AppResult<i64> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f32(&mut self) -> AppResult<f32> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f64(&mut self) -> AppResult<f64> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_string(&mut self) -> AppResult<String> {
        let len_u64 = self.read_u64()?;
        let len = usize::try_from(len_u64)
            .map_err(|_| AppError::Runtime("GGUF string length overflow".to_string()))?;
        if len > MAX_GGUF_STRING_BYTES {
            return Err(AppError::Runtime("GGUF string exceeds limit".to_string()));
        }
        let raw = self.read_bytes(len)?;
        std::str::from_utf8(raw)
            .map(str::to_string)
            .map_err(|_| AppError::Runtime("invalid UTF-8 in GGUF string".to_string()))
    }
}

#[derive(Debug, Clone)]
enum MetaValue {
    Int(i64),
    Float(f64),
    Str(String),
    StrArray(Vec<String>),
    Other,
}

impl MetaValue {
    fn as_i64(&self) -> Option<i64> {
        match self {
            MetaValue::Int(v) => Some(*v),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            MetaValue::Float(v) => Some(*v),
            MetaValue::Int(v) => Some(*v as f64),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            MetaValue::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

fn read_meta_value(cursor: &mut Cursor<'_>, vtype: u32, key: &str) -> AppResult<MetaValue> {
    match vtype {
        0 => Ok(MetaValue::Int(i64::from(cursor.read_u8()?))),
        1 => Ok(MetaValue::Int(i64::from(cursor.read_u8()? as i8))),
        2 => Ok(MetaValue::Int(i64::from(cursor.read_u16()?))),
        3 => Ok(MetaValue::Int(i64::from(cursor.read_u16()? as i16))),
        4 => Ok(MetaValue::Int(i64::from(cursor.read_u32()?))),
        5 => Ok(MetaValue::Int(i64::from(cursor.read_i32()?))),
        6 => Ok(MetaValue::Float(f64::from(cursor.read_f32()?))),
        7 => Ok(MetaValue::Int(i64::from(cursor.read_u8()? != 0))),
        8 => Ok(MetaValue::Str(cursor.read_string()?)),
        9 => {
            let elem_type = cursor.read_u32()?;
            let count = cursor.read_u64()?;
            if count > MAX_GGUF_ARRAY_COUNT {
                return Err(AppError::Runtime("GGUF array exceeds limit".to_string()));
            }
            if elem_type == 8 && key == "tokenizer.ggml.tokens" {
                let mut items = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    items.push(cursor.read_string()?);
                }
                Ok(MetaValue::StrArray(items))
            } else {
                for _ in 0..count {
                    skip_scalar_meta_value(cursor, elem_type)?;
                }
                Ok(MetaValue::Other)
            }
        }
        10 => Ok(MetaValue::Int(i64::try_from(cursor.read_u64()?).map_err(
            |_| AppError::Runtime("GGUF u64 metadata overflow".to_string()),
        )?)),
        11 => Ok(MetaValue::Int(cursor.read_i64()?)),
        12 => Ok(MetaValue::Float(cursor.read_f64()?)),
        other => Err(AppError::Runtime(format!(
            "unsupported GGUF metadata value type: {other}"
        ))),
    }
}

fn skip_scalar_meta_value(cursor: &mut Cursor<'_>, vtype: u32) -> AppResult<()> {
    match vtype {
        0 | 1 | 7 => {
            cursor.read_bytes(1)?;
        }
        2 | 3 => {
            cursor.read_bytes(2)?;
        }
        4..=6 => {
            cursor.read_bytes(4)?;
        }
        8 => {
            let len_u64 = cursor.read_u64()?;
            let len = usize::try_from(len_u64)
                .map_err(|_| AppError::Runtime("GGUF string length overflow".to_string()))?;
            if len > MAX_GGUF_STRING_BYTES {
                return Err(AppError::Runtime("GGUF string exceeds limit".to_string()));
            }
            cursor.read_bytes(len)?;
        }
        10..=12 => {
            cursor.read_bytes(8)?;
        }
        other => {
            return Err(AppError::Runtime(format!(
                "unsupported GGUF array element type: {other}"
            )));
        }
    }
    Ok(())
}

fn align_up(offset: usize, alignment: usize) -> AppResult<usize> {
    if alignment == 0 {
        return Err(AppError::Runtime(
            "GGUF alignment cannot be zero".to_string(),
        ));
    }
    let rem = offset % alignment;
    if rem == 0 {
        Ok(offset)
    } else {
        offset
            .checked_add(alignment - rem)
            .ok_or_else(|| AppError::Runtime("GGUF alignment overflow".to_string()))
    }
}

fn ggml_row_bytes(ggml_type: u32, row_elems: usize) -> AppResult<usize> {
    let (block_elems, block_bytes) = match ggml_type {
        GGML_TYPE_F32 => (1, 4),
        GGML_TYPE_F16 => (1, 2),
        GGML_TYPE_Q4_0 => (32, 18),
        GGML_TYPE_Q5_0 => (32, 22),
        GGML_TYPE_Q8_0 => (32, 34),
        GGML_TYPE_Q4_K => (256, 144),
        GGML_TYPE_Q6_K => (256, 210),
        other => {
            return Err(AppError::Runtime(format!(
                "unsupported GGML tensor type {other} in embedding model"
            )));
        }
    };
    if row_elems == 0 || !row_elems.is_multiple_of(block_elems) {
        return Err(AppError::Runtime(format!(
            "tensor row length {row_elems} is not divisible by block size {block_elems} for type {ggml_type}"
        )));
    }
    (row_elems / block_elems)
        .checked_mul(block_bytes)
        .ok_or_else(|| AppError::Runtime("tensor byte size overflow".to_string()))
}

#[inline]
fn fp16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1F;
    let mant = u32::from(h & 0x03FF);
    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut e = 1_i32;
            let mut m = mant;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | (((e + 112) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        sign | ((u32::from(exp) + 112) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

#[inline]
fn read_le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

#[inline]
fn read_le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn dequantize_row_into(ggml_type: u32, src: &[u8], dst: &mut [f32]) -> AppResult<()> {
    let n = dst.len();
    match ggml_type {
        GGML_TYPE_F32 => {
            for (out, chunk) in dst.iter_mut().zip(src.chunks_exact(4)) {
                *out = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            }
        }
        GGML_TYPE_F16 => {
            for (out, chunk) in dst.iter_mut().zip(src.chunks_exact(2)) {
                *out = fp16_to_f32(read_le_u16(chunk));
            }
        }
        GGML_TYPE_Q4_0 => {
            for i in 0..(n / 32) {
                let b = &src[i * 18..i * 18 + 18];
                let d = fp16_to_f32(read_le_u16(b));
                for j in 0..16 {
                    let q = b[2 + j];
                    dst[i * 32 + j] = (i32::from(q & 0x0F) - 8) as f32 * d;
                    dst[i * 32 + j + 16] = (i32::from(q >> 4) - 8) as f32 * d;
                }
            }
        }
        GGML_TYPE_Q5_0 => {
            for i in 0..(n / 32) {
                let b = &src[i * 22..i * 22 + 22];
                let d = fp16_to_f32(read_le_u16(b));
                let qh = read_le_u32(&b[2..6]);
                for j in 0..16 {
                    let q = b[6 + j];
                    let x0 = i32::from(q & 0x0F) | (i32::from(((qh >> j) << 4) as u8) & 0x10);
                    let x1 = i32::from(q >> 4) | (i32::from((qh >> (j + 12)) as u8) & 0x10);
                    dst[i * 32 + j] = (x0 - 16) as f32 * d;
                    dst[i * 32 + j + 16] = (x1 - 16) as f32 * d;
                }
            }
        }
        GGML_TYPE_Q8_0 => {
            for i in 0..(n / 32) {
                let b = &src[i * 34..i * 34 + 34];
                let d = fp16_to_f32(read_le_u16(b));
                let qs = &b[2..34];
                for j in 0..32 {
                    dst[i * 32 + j] = f32::from(qs[j] as i8) * d;
                }
            }
        }
        GGML_TYPE_Q4_K => {
            for i in 0..(n / 256) {
                let b = &src[i * 144..i * 144 + 144];
                let d = fp16_to_f32(read_le_u16(&b[0..2]));
                let min_v = fp16_to_f32(read_le_u16(&b[2..4]));
                let scales = &b[4..16];
                let qs = &b[16..144];
                let y = &mut dst[i * 256..(i + 1) * 256];
                let mut yi = 0;
                for j in 0..4 {
                    let ql = &qs[32 * j..32 * (j + 1)];
                    for h in 0..2 {
                        let idx = 2 * j + h;
                        let (sc, mn) = if idx < 4 {
                            (f32::from(scales[idx] & 63), f32::from(scales[idx + 4] & 63))
                        } else {
                            (
                                f32::from((scales[idx + 4] & 0x0F) | ((scales[idx - 4] >> 6) << 4)),
                                f32::from((scales[idx + 4] >> 4) | ((scales[idx] >> 6) << 4)),
                            )
                        };
                        let dl = d * sc;
                        let ml = min_v * mn;
                        for &byte in ql {
                            let q = if h == 0 { byte & 0x0F } else { byte >> 4 };
                            y[yi] = dl * f32::from(q) - ml;
                            yi += 1;
                        }
                    }
                }
            }
        }
        GGML_TYPE_Q6_K => {
            for i in 0..(n / 256) {
                let b = &src[i * 210..i * 210 + 210];
                let d = fp16_to_f32(read_le_u16(&b[208..210]));
                let y = &mut dst[i * 256..(i + 1) * 256];
                for nn in 0..2 {
                    let ql = &b[64 * nn..64 * (nn + 1)];
                    let qh = &b[128 + 32 * nn..128 + 32 * (nn + 1)];
                    let sc = &b[192 + 8 * nn..192 + 8 * (nn + 1)];
                    for l in 0..32 {
                        let is = l / 16;
                        let lows = [ql[l] & 0x0F, ql[l + 32] & 0x0F, ql[l] >> 4, ql[l + 32] >> 4];
                        for (k, &low) in lows.iter().enumerate() {
                            let q = i32::from(low | (((qh[l] >> (2 * k)) & 3) << 4)) - 32;
                            y[128 * nn + 32 * k + l] =
                                d * f32::from(sc[is + 2 * k] as i8) * q as f32;
                        }
                    }
                }
            }
        }
        other => {
            return Err(AppError::Runtime(format!(
                "unsupported GGML tensor type {other} during dequantization"
            )));
        }
    }
    Ok(())
}

#[inline]
fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    let mut s0 = 0.0_f32;
    let mut s1 = 0.0_f32;
    let mut s2 = 0.0_f32;
    let mut s3 = 0.0_f32;
    let n = a.len();
    let chunks = n / 4;
    for i in 0..chunks {
        let base = i * 4;
        s0 += a[base] * b[base];
        s1 += a[base + 1] * b[base + 1];
        s2 += a[base + 2] * b[base + 2];
        s3 += a[base + 3] * b[base + 3];
    }
    let mut total = (s0 + s1) + (s2 + s3);
    for i in (chunks * 4)..n {
        total += a[i] * b[i];
    }
    total
}

#[inline]
fn gelu_tanh(x: f32) -> f32 {
    const SQRT_2_OVER_PI: f32 = 0.797_884_6;
    const COEFF: f32 = 0.044_715;
    0.5 * x * (1.0 + (SQRT_2_OVER_PI * (x + COEFF * x * x * x)).tanh())
}

fn layer_norm_inplace(x: &mut [f32], seq_len: usize, dim: usize, w: &[f32], b: &[f32], eps: f64) {
    for t in 0..seq_len {
        let row = &mut x[t * dim..(t + 1) * dim];
        let mean = row.iter().map(|&v| f64::from(v)).sum::<f64>() / dim as f64;
        let var = row
            .iter()
            .map(|&v| {
                let d = f64::from(v) - mean;
                d * d
            })
            .sum::<f64>()
            / dim as f64;
        let inv_std = 1.0 / (var + eps).sqrt();
        for i in 0..dim {
            let norm = ((f64::from(row[i]) - mean) * inv_std) as f32;
            row[i] = norm * w[i] + b[i];
        }
    }
}

fn fold_latin_accent(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
        'ł' => 'l',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
        'ř' | 'ŕ' => 'r',
        'ś' | 'š' | 'ş' => 's',
        'ť' | 'ţ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

fn is_combining_mark(c: char) -> bool {
    let cp = c as u32;
    (0x0300..=0x036F).contains(&cp)
        || (0x1AB0..=0x1AFF).contains(&cp)
        || (0x1DC0..=0x1DFF).contains(&cp)
        || (0x20D0..=0x20FF).contains(&cp)
        || (0xFE20..=0xFE2F).contains(&cp)
}

fn is_cjk(c: char) -> bool {
    let cp = c as u32;
    (0x4E00..=0x9FFF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0x20000..=0x2A6DF).contains(&cp)
        || (0x2A700..=0x2B73F).contains(&cp)
        || (0x2B740..=0x2B81F).contains(&cp)
        || (0x2B820..=0x2CEAF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x2F800..=0x2FA1F).contains(&cp)
}

fn is_bert_punctuation(c: char) -> bool {
    if c.is_ascii_punctuation() {
        return true;
    }
    let cp = c as u32;
    (0x2000..=0x206F).contains(&cp)
        || (0x2E00..=0x2E7F).contains(&cp)
        || (0x3000..=0x303F).contains(&cp)
        || (0xFF00..=0xFF0F).contains(&cp)
        || (0xFF1A..=0xFF20).contains(&cp)
        || (0xFF3B..=0xFF40).contains(&cp)
        || (0xFF5B..=0xFF65).contains(&cp)
}

/// Splits input text into BERT basic-tokenizer pieces: lowercased, accent-folded,
/// separated on whitespace, punctuation, and CJK ideographs.
fn basic_tokenize(text: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    for raw in text.chars() {
        if raw == '\0' || raw == '\u{FFFD}' || (raw.is_control() && !raw.is_whitespace()) {
            continue;
        }
        if raw.is_whitespace() {
            if !current.is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
            continue;
        }
        if is_combining_mark(raw) {
            continue;
        }
        for lower in raw.to_lowercase() {
            let folded = fold_latin_accent(lower);
            if is_bert_punctuation(folded) || is_cjk(folded) {
                if !current.is_empty() {
                    pieces.push(std::mem::take(&mut current));
                }
                pieces.push(folded.to_string());
            } else {
                current.push(folded);
            }
        }
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

impl BertEmbedder {
    pub fn load(path: &Path) -> AppResult<Self> {
        let data = fs::read(path).map_err(|error| {
            AppError::Runtime(format!(
                "failed to read embedding model {}: {error}",
                path.display()
            ))
        })?;
        Self::from_bytes(data)
    }

    pub fn from_bytes(data: Vec<u8>) -> AppResult<Self> {
        let (
            n_layer,
            n_embd,
            n_ff,
            n_head,
            max_ctx,
            layer_norm_eps,
            pooling_type,
            vocab,
            cls_token_id,
            sep_token_id,
            unk_token_id,
            tensors,
        ) = parse_gguf_bert(&data)?;

        if n_layer == 0 || n_embd == 0 || n_ff == 0 || n_head == 0 || max_ctx < 2 {
            return Err(AppError::Runtime(
                "invalid BERT hyperparameters in embedding model".to_string(),
            ));
        }
        if !n_embd.is_multiple_of(n_head) {
            return Err(AppError::Runtime(
                "BERT embedding_length is not divisible by head_count".to_string(),
            ));
        }
        if pooling_type != POOLING_CLS && pooling_type != POOLING_MEAN {
            return Err(AppError::Runtime(format!(
                "unsupported BERT pooling_type {pooling_type}"
            )));
        }

        let req = |name: &str| -> AppResult<TensorInfo> {
            tensors.get(name).cloned().ok_or_else(|| {
                AppError::Runtime(format!("missing tensor {name} in embedding model"))
            })
        };

        let token_embd = req("token_embd.weight")?;
        let position_embd = req("position_embd.weight")?;
        let token_types = req("token_types.weight")?;
        let token_embd_norm_w = req("token_embd_norm.weight")?;
        let token_embd_norm_b = req("token_embd_norm.bias")?;

        let check_2d = |t: &TensorInfo, name: &str, in_d: usize, out_d: usize| -> AppResult<()> {
            if t.dims.len() != 2 || t.dims[0] != in_d || t.dims[1] != out_d {
                return Err(AppError::Runtime(format!(
                    "tensor {name} has shape {:?}, expected [{in_d}, {out_d}]",
                    t.dims
                )));
            }
            Ok(())
        };
        let check_1d = |t: &TensorInfo, name: &str, d: usize| -> AppResult<()> {
            if t.dims.len() != 1 || t.dims[0] != d {
                return Err(AppError::Runtime(format!(
                    "tensor {name} has shape {:?}, expected [{d}]",
                    t.dims
                )));
            }
            Ok(())
        };

        if token_embd.dims.len() != 2 || token_embd.dims[0] != n_embd {
            return Err(AppError::Runtime(
                "token_embd.weight has invalid shape".to_string(),
            ));
        }
        check_2d(&position_embd, "position_embd.weight", n_embd, max_ctx)?;
        if token_types.dims.len() != 2 || token_types.dims[0] != n_embd || token_types.dims[1] == 0
        {
            return Err(AppError::Runtime(
                "token_types.weight has invalid shape".to_string(),
            ));
        }
        check_1d(&token_embd_norm_w, "token_embd_norm.weight", n_embd)?;
        check_1d(&token_embd_norm_b, "token_embd_norm.bias", n_embd)?;

        let mut layers = Vec::with_capacity(n_layer);
        for l in 0..n_layer {
            let tn = |suf: &str| format!("blk.{l}.{suf}");
            let attn_q_w = req(&tn("attn_q.weight"))?;
            let attn_q_b = req(&tn("attn_q.bias"))?;
            let attn_k_w = req(&tn("attn_k.weight"))?;
            let attn_k_b = req(&tn("attn_k.bias"))?;
            let attn_v_w = req(&tn("attn_v.weight"))?;
            let attn_v_b = req(&tn("attn_v.bias"))?;
            let attn_out_w = req(&tn("attn_output.weight"))?;
            let attn_out_b = req(&tn("attn_output.bias"))?;
            let attn_out_norm_w = req(&tn("attn_output_norm.weight"))?;
            let attn_out_norm_b = req(&tn("attn_output_norm.bias"))?;
            let ffn_up_w = req(&tn("ffn_up.weight"))?;
            let ffn_up_b = req(&tn("ffn_up.bias"))?;
            let ffn_down_w = req(&tn("ffn_down.weight"))?;
            let ffn_down_b = req(&tn("ffn_down.bias"))?;
            let layer_out_norm_w = req(&tn("layer_output_norm.weight"))?;
            let layer_out_norm_b = req(&tn("layer_output_norm.bias"))?;

            check_2d(&attn_q_w, &tn("attn_q.weight"), n_embd, n_embd)?;
            check_1d(&attn_q_b, &tn("attn_q.bias"), n_embd)?;
            check_2d(&attn_k_w, &tn("attn_k.weight"), n_embd, n_embd)?;
            check_1d(&attn_k_b, &tn("attn_k.bias"), n_embd)?;
            check_2d(&attn_v_w, &tn("attn_v.weight"), n_embd, n_embd)?;
            check_1d(&attn_v_b, &tn("attn_v.bias"), n_embd)?;
            check_2d(&attn_out_w, &tn("attn_output.weight"), n_embd, n_embd)?;
            check_1d(&attn_out_b, &tn("attn_output.bias"), n_embd)?;
            check_1d(&attn_out_norm_w, &tn("attn_output_norm.weight"), n_embd)?;
            check_1d(&attn_out_norm_b, &tn("attn_output_norm.bias"), n_embd)?;
            check_2d(&ffn_up_w, &tn("ffn_up.weight"), n_embd, n_ff)?;
            check_1d(&ffn_up_b, &tn("ffn_up.bias"), n_ff)?;
            check_2d(&ffn_down_w, &tn("ffn_down.weight"), n_ff, n_embd)?;
            check_1d(&ffn_down_b, &tn("ffn_down.bias"), n_embd)?;
            check_1d(&layer_out_norm_w, &tn("layer_output_norm.weight"), n_embd)?;
            check_1d(&layer_out_norm_b, &tn("layer_output_norm.bias"), n_embd)?;

            layers.push(LayerTensors {
                attn_q_w,
                attn_q_b,
                attn_k_w,
                attn_k_b,
                attn_v_w,
                attn_v_b,
                attn_out_w,
                attn_out_b,
                attn_out_norm_w,
                attn_out_norm_b,
                ffn_up_w,
                ffn_up_b,
                ffn_down_w,
                ffn_down_b,
                layer_out_norm_w,
                layer_out_norm_b,
            });
        }

        let head_dim = n_embd / n_head;
        Ok(Self {
            data,
            n_layer,
            n_embd,
            n_ff,
            n_head,
            head_dim,
            max_ctx,
            layer_norm_eps,
            pooling_type,
            vocab,
            cls_token_id,
            sep_token_id,
            unk_token_id,
            token_embd,
            position_embd,
            token_types,
            token_embd_norm_w,
            token_embd_norm_b,
            layers,
        })
    }

    /// Tokenizes `text` using GGUF's `▁`-prefixed WordPiece vocabulary.
    pub fn tokenize(&self, text: &str) -> Vec<usize> {
        let mut ids = Vec::new();
        ids.push(self.cls_token_id);
        let max_body = self.max_ctx.saturating_sub(2);
        let mut candidate = String::new();

        'pieces: for piece in basic_tokenize(text) {
            if ids.len() > max_body {
                break;
            }
            if piece.chars().count() > MAX_WORDPIECE_CHARS {
                ids.push(self.unk_token_id);
                continue;
            }
            candidate.clear();
            candidate.push(WORD_START_PREFIX);
            candidate.push_str(&piece);

            let mut start = 0_usize;
            let mut sub_ids = Vec::new();
            let mut matched_all = true;
            while start < candidate.len() {
                let mut end = candidate.len();
                let mut found = None;
                while end > start {
                    if let Some(&id) = self.vocab.get(&candidate[start..end]) {
                        found = Some(id);
                        break;
                    }
                    // Step back one UTF-8 character boundary.
                    end = candidate[..end]
                        .char_indices()
                        .next_back()
                        .map_or(start, |(idx, _)| idx);
                }
                match found {
                    Some(id) => {
                        sub_ids.push(id);
                        start = end;
                    }
                    None => {
                        matched_all = false;
                        break;
                    }
                }
            }

            if matched_all {
                for id in sub_ids {
                    if ids.len() > max_body {
                        break 'pieces;
                    }
                    ids.push(id);
                }
            } else {
                ids.push(self.unk_token_id);
            }
        }

        ids.push(self.sep_token_id);
        ids
    }

    fn dequantize_row(&self, tensor: &TensorInfo, row: usize, dst: &mut [f32]) -> AppResult<()> {
        let row_elems = tensor.row_elems();
        if row >= tensor.n_rows() || dst.len() != row_elems {
            return Err(AppError::Runtime(
                "tensor row lookup out of bounds".to_string(),
            ));
        }
        let row_bytes = ggml_row_bytes(tensor.ggml_type, row_elems)?;
        let start = tensor.byte_start + row * row_bytes;
        let end = start + row_bytes;
        if end > tensor.byte_end {
            return Err(AppError::Runtime("tensor slice out of bounds".to_string()));
        }
        dequantize_row_into(tensor.ggml_type, &self.data[start..end], dst)
    }

    fn load_vec(&self, tensor: &TensorInfo, dst: &mut [f32]) -> AppResult<()> {
        self.dequantize_row(tensor, 0, dst)
    }

    /// Computes `out[t, o] = dot(weight[o], x[t]) + bias[o]` for all `t in 0..seq_len`.
    #[allow(clippy::too_many_arguments)]
    fn linear_batch(
        &self,
        weight: &TensorInfo,
        bias: &TensorInfo,
        x: &[f32],
        seq_len: usize,
        out: &mut [f32],
        w_scratch: &mut [f32],
        b_scratch: &mut [f32],
    ) -> AppResult<()> {
        let in_dim = weight.dims[0];
        let out_dim = weight.dims[1];
        self.load_vec(bias, &mut b_scratch[..out_dim])?;
        let w_row = &mut w_scratch[..in_dim];
        for (o, &b_val) in b_scratch[..out_dim].iter().enumerate() {
            self.dequantize_row(weight, o, w_row)?;
            for t in 0..seq_len {
                let x_row = &x[t * in_dim..(t + 1) * in_dim];
                out[t * out_dim + o] = dot_f32(w_row, x_row) + b_val;
            }
        }
        Ok(())
    }

    /// Runs the full BERT forward pass and returns an L2-normalized embedding.
    pub fn embed(&self, text: &str) -> AppResult<Vec<f32>> {
        let token_ids = self.tokenize(text);
        self.embed_token_ids(&token_ids)
    }

    fn embed_token_ids(&self, token_ids: &[usize]) -> AppResult<Vec<f32>> {
        let seq_len = token_ids.len();
        if seq_len == 0 || seq_len > self.max_ctx {
            return Err(AppError::Runtime(
                "invalid embedding sequence length".to_string(),
            ));
        }
        let d = self.n_embd;
        let ff = self.n_ff;
        let n_head = self.n_head;
        let head_dim = self.head_dim;
        let scale = 1.0 / (head_dim as f32).sqrt();

        let mut x = vec![0.0_f32; seq_len * d];
        let mut row_tmp = vec![0.0_f32; d];
        let mut type_zero = vec![0.0_f32; d];
        self.dequantize_row(&self.token_types, 0, &mut type_zero)?;

        let vocab_size = self.token_embd.n_rows();
        for (t, &raw_id) in token_ids.iter().enumerate() {
            let tid = if raw_id < vocab_size {
                raw_id
            } else {
                self.unk_token_id.min(vocab_size - 1)
            };
            self.dequantize_row(&self.token_embd, tid, &mut x[t * d..(t + 1) * d])?;
            self.dequantize_row(&self.position_embd, t, &mut row_tmp)?;
            for i in 0..d {
                x[t * d + i] += row_tmp[i] + type_zero[i];
            }
        }

        let mut norm_w = vec![0.0_f32; d];
        let mut norm_b = vec![0.0_f32; d];
        self.load_vec(&self.token_embd_norm_w, &mut norm_w)?;
        self.load_vec(&self.token_embd_norm_b, &mut norm_b)?;
        layer_norm_inplace(&mut x, seq_len, d, &norm_w, &norm_b, self.layer_norm_eps);

        let mut q = vec![0.0_f32; seq_len * d];
        let mut k = vec![0.0_f32; seq_len * d];
        let mut v = vec![0.0_f32; seq_len * d];
        let mut attn_ctx = vec![0.0_f32; seq_len * d];
        let mut proj = vec![0.0_f32; seq_len * d];
        let mut ff_buf = vec![0.0_f32; seq_len * ff];
        let mut scores = vec![0.0_f32; seq_len];
        let mut w_scratch = vec![0.0_f32; d.max(ff)];
        let mut b_scratch = vec![0.0_f32; d.max(ff)];

        for layer in &self.layers {
            self.linear_batch(
                &layer.attn_q_w,
                &layer.attn_q_b,
                &x,
                seq_len,
                &mut q,
                &mut w_scratch,
                &mut b_scratch,
            )?;
            self.linear_batch(
                &layer.attn_k_w,
                &layer.attn_k_b,
                &x,
                seq_len,
                &mut k,
                &mut w_scratch,
                &mut b_scratch,
            )?;
            self.linear_batch(
                &layer.attn_v_w,
                &layer.attn_v_b,
                &x,
                seq_len,
                &mut v,
                &mut w_scratch,
                &mut b_scratch,
            )?;

            attn_ctx.fill(0.0);
            for h in 0..n_head {
                let h_off = h * head_dim;
                for t in 0..seq_len {
                    let q_slice = &q[t * d + h_off..t * d + h_off + head_dim];
                    let mut max_score = f32::NEG_INFINITY;
                    for s in 0..seq_len {
                        let k_slice = &k[s * d + h_off..s * d + h_off + head_dim];
                        let sc = dot_f32(q_slice, k_slice) * scale;
                        scores[s] = sc;
                        if sc > max_score {
                            max_score = sc;
                        }
                    }
                    let mut sum_exp = 0.0_f32;
                    for sc in &mut scores[..seq_len] {
                        let e = (*sc - max_score).exp();
                        *sc = e;
                        sum_exp += e;
                    }
                    let inv_sum = 1.0 / sum_exp;
                    let out_slice = &mut attn_ctx[t * d + h_off..t * d + h_off + head_dim];
                    for (s, &w_raw) in scores[..seq_len].iter().enumerate() {
                        let weight = w_raw * inv_sum;
                        let v_slice = &v[s * d + h_off..s * d + h_off + head_dim];
                        for j in 0..head_dim {
                            out_slice[j] += weight * v_slice[j];
                        }
                    }
                }
            }

            self.linear_batch(
                &layer.attn_out_w,
                &layer.attn_out_b,
                &attn_ctx,
                seq_len,
                &mut proj,
                &mut w_scratch,
                &mut b_scratch,
            )?;
            for i in 0..(seq_len * d) {
                x[i] += proj[i];
            }
            self.load_vec(&layer.attn_out_norm_w, &mut norm_w)?;
            self.load_vec(&layer.attn_out_norm_b, &mut norm_b)?;
            layer_norm_inplace(&mut x, seq_len, d, &norm_w, &norm_b, self.layer_norm_eps);

            self.linear_batch(
                &layer.ffn_up_w,
                &layer.ffn_up_b,
                &x,
                seq_len,
                &mut ff_buf,
                &mut w_scratch,
                &mut b_scratch,
            )?;
            for val in &mut ff_buf {
                *val = gelu_tanh(*val);
            }
            self.linear_batch(
                &layer.ffn_down_w,
                &layer.ffn_down_b,
                &ff_buf,
                seq_len,
                &mut proj,
                &mut w_scratch,
                &mut b_scratch,
            )?;
            for i in 0..(seq_len * d) {
                x[i] += proj[i];
            }
            self.load_vec(&layer.layer_out_norm_w, &mut norm_w)?;
            self.load_vec(&layer.layer_out_norm_b, &mut norm_b)?;
            layer_norm_inplace(&mut x, seq_len, d, &norm_w, &norm_b, self.layer_norm_eps);
        }

        let pooled = match self.pooling_type {
            POOLING_MEAN => {
                let mut avg = vec![0.0_f32; d];
                for t in 0..seq_len {
                    for i in 0..d {
                        avg[i] += x[t * d + i];
                    }
                }
                let inv = 1.0 / seq_len as f32;
                for v in &mut avg {
                    *v *= inv;
                }
                avg
            }
            _ => x[..d].to_vec(),
        };

        debug_assert_eq!(self.n_layer, self.layers.len());
        normalize_embedding(pooled)
    }
}

#[allow(clippy::type_complexity)]
fn parse_gguf_bert(
    bytes: &[u8],
) -> AppResult<(
    usize,
    usize,
    usize,
    usize,
    usize,
    f64,
    i64,
    HashMap<String, usize>,
    usize,
    usize,
    usize,
    HashMap<String, TensorInfo>,
)> {
    let mut cursor = Cursor::new(bytes);
    let magic = cursor.read_bytes(4)?;
    if magic != GGUF_MAGIC {
        return Err(AppError::Runtime("invalid GGUF magic header".to_string()));
    }
    let version = cursor.read_u32()?;
    if version != 2 && version != 3 {
        return Err(AppError::Runtime(format!(
            "unsupported GGUF version {version}"
        )));
    }
    let n_tensors = cursor.read_u64()?;
    let n_kv = cursor.read_u64()?;
    if n_tensors > MAX_GGUF_TENSORS || n_kv > MAX_GGUF_KV_COUNT {
        return Err(AppError::Runtime(
            "GGUF header counts exceed safety limits".to_string(),
        ));
    }

    let mut meta = HashMap::new();
    let mut tokens = None;
    for _ in 0..n_kv {
        let key = cursor.read_string()?;
        let vtype = cursor.read_u32()?;
        let value = read_meta_value(&mut cursor, vtype, &key)?;
        if let MetaValue::StrArray(list) = value {
            if key == "tokenizer.ggml.tokens" {
                tokens = Some(list);
            }
        } else {
            meta.insert(key, value);
        }
    }

    let arch = meta
        .get("general.architecture")
        .and_then(MetaValue::as_str)
        .unwrap_or("");
    if arch != "bert" {
        return Err(AppError::Runtime(format!(
            "expected BERT embedding GGUF model, got architecture {arch:?}"
        )));
    }

    let get_usize = |key: &str, default: usize| -> AppResult<usize> {
        match meta.get(key).and_then(MetaValue::as_i64) {
            Some(v) if v >= 0 => usize::try_from(v)
                .map_err(|_| AppError::Runtime(format!("metadata {key} overflow"))),
            Some(v) => Err(AppError::Runtime(format!(
                "metadata {key} is negative: {v}"
            ))),
            None => Ok(default),
        }
    };

    let alignment = get_usize("general.alignment", DEFAULT_ALIGNMENT)?;
    let n_layer = get_usize("bert.block_count", 0)?;
    let n_embd = get_usize("bert.embedding_length", 0)?;
    let n_ff = get_usize("bert.feed_forward_length", 0)?;
    let n_head = get_usize("bert.attention.head_count", 0)?;
    let max_ctx = get_usize("bert.context_length", 512)?;
    let layer_norm_eps = meta
        .get("bert.attention.layer_norm_epsilon")
        .and_then(MetaValue::as_f64)
        .unwrap_or(1e-12);
    let pooling_type = meta
        .get("bert.pooling_type")
        .and_then(MetaValue::as_i64)
        .unwrap_or(POOLING_CLS);
    let cls_token_id = get_usize("tokenizer.ggml.cls_token_id", 101)?;
    // GGUF files historically spell this key `seperator_token_id`.
    let sep_token_id = if meta.contains_key("tokenizer.ggml.seperator_token_id") {
        get_usize("tokenizer.ggml.seperator_token_id", 102)?
    } else if meta.contains_key("tokenizer.ggml.separator_token_id") {
        get_usize("tokenizer.ggml.separator_token_id", 102)?
    } else {
        get_usize("tokenizer.ggml.eos_token_id", 102)?
    };
    let unk_token_id = get_usize("tokenizer.ggml.unknown_token_id", 100)?;

    let token_list = tokens.ok_or_else(|| {
        AppError::Runtime("embedding model is missing tokenizer.ggml.tokens".to_string())
    })?;
    let mut vocab = HashMap::with_capacity(token_list.len());
    for (idx, tok) in token_list.into_iter().enumerate() {
        vocab.entry(tok).or_insert(idx);
    }

    let mut raw_tensors = Vec::with_capacity(n_tensors as usize);
    for _ in 0..n_tensors {
        let name = cursor.read_string()?;
        let n_dims = cursor.read_u32()?;
        if n_dims == 0 || n_dims > 4 {
            return Err(AppError::Runtime(format!(
                "invalid tensor rank {n_dims} for {name}"
            )));
        }
        let mut dims = Vec::with_capacity(n_dims as usize);
        for _ in 0..n_dims {
            let d = usize::try_from(cursor.read_u64()?)
                .map_err(|_| AppError::Runtime(format!("dimension overflow for {name}")))?;
            dims.push(d);
        }
        let ggml_type = cursor.read_u32()?;
        let offset = usize::try_from(cursor.read_u64()?)
            .map_err(|_| AppError::Runtime(format!("offset overflow for {name}")))?;
        raw_tensors.push((name, dims, ggml_type, offset));
    }

    let data_offset = align_up(cursor.pos, alignment)?;
    let mut tensors = HashMap::with_capacity(raw_tensors.len());
    for (name, dims, ggml_type, offset) in raw_tensors {
        let row_elems = dims[0];
        let n_rows = if dims.len() <= 1 {
            1
        } else {
            dims[1..]
                .iter()
                .try_fold(1_usize, |acc, &d| acc.checked_mul(d))
                .ok_or_else(|| {
                    AppError::Runtime(format!("tensor element count overflow: {name}"))
                })?
        };
        let row_bytes = ggml_row_bytes(ggml_type, row_elems)?;
        let byte_len = row_bytes
            .checked_mul(n_rows)
            .ok_or_else(|| AppError::Runtime(format!("tensor byte size overflow: {name}")))?;
        let byte_start = data_offset
            .checked_add(offset)
            .ok_or_else(|| AppError::Runtime(format!("tensor start overflow: {name}")))?;
        let byte_end = byte_start
            .checked_add(byte_len)
            .ok_or_else(|| AppError::Runtime(format!("tensor end overflow: {name}")))?;
        if byte_end > bytes.len() {
            return Err(AppError::Runtime(format!(
                "tensor {name} extends past end of GGUF file"
            )));
        }
        tensors.insert(
            name,
            TensorInfo {
                dims,
                ggml_type,
                byte_start,
                byte_end,
            },
        );
    }

    Ok((
        n_layer,
        n_embd,
        n_ff,
        n_head,
        max_ctx,
        layer_norm_eps,
        pooling_type,
        vocab,
        cls_token_id,
        sep_token_id,
        unk_token_id,
        tensors,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn rejects_invalid_magic_and_truncated_gguf() {
        assert!(BertEmbedder::from_bytes(b"NOPE1234".to_vec()).is_err());
        assert!(BertEmbedder::from_bytes(b"GGUF\x03\x00\x00\x00".to_vec()).is_err());
    }

    #[test]
    fn fp16_and_quant_dequantizers_match_reference_values() {
        assert_eq!(fp16_to_f32(0x0000), 0.0);
        assert_eq!(fp16_to_f32(0x3C00), 1.0);
        assert_eq!(fp16_to_f32(0xBC00), -1.0);
        assert!((fp16_to_f32(0x3800) - 0.5).abs() < 1e-7);

        // Q8_0: d=0.5 (0x3800), qs[0]=2, qs[1]=-4, rest 0
        let mut q8 = [0_u8; 34];
        q8[0..2].copy_from_slice(&0x3800_u16.to_le_bytes());
        q8[2] = 2;
        q8[3] = (-4_i8) as u8;
        let mut out = [0.0_f32; 32];
        dequantize_row_into(GGML_TYPE_Q8_0, &q8, &mut out).unwrap();
        assert!((out[0] - 1.0).abs() < 1e-6);
        assert!((out[1] - -2.0).abs() < 1e-6);

        // Q5_0: d=1.0 (0x3C00), qh=1 (bit 0 sets x0's 5th bit -> 16+q0), qs[0]=0x03 -> x0=19-16=3, x1=0-16=-16
        let mut q5 = [0_u8; 22];
        q5[0..2].copy_from_slice(&0x3C00_u16.to_le_bytes());
        q5[2..6].copy_from_slice(&1_u32.to_le_bytes());
        q5[6] = 0x03;
        dequantize_row_into(GGML_TYPE_Q5_0, &q5, &mut out).unwrap();
        assert!((out[0] - 3.0).abs() < 1e-6);
        assert!((out[16] - -16.0).abs() < 1e-6);

        // Q4_K: d=1.0, dmin=0.0, scales[0]=2, qs[0]=0x35 -> y[0]=2*5=10, y[32]=0
        let mut q4k = [0_u8; 144];
        q4k[0..2].copy_from_slice(&0x3C00_u16.to_le_bytes());
        q4k[4] = 2;
        q4k[16] = 0x35;
        let mut out256 = [0.0_f32; 256];
        dequantize_row_into(GGML_TYPE_Q4_K, &q4k, &mut out256).unwrap();
        assert!((out256[0] - 10.0).abs() < 1e-6);
        assert!((out256[32] - 0.0).abs() < 1e-6);

        // Q6_K: d=1.0 (at 208), sc[0]=2 (at 192), ql[0]=0x05, qh[0]=0x01 -> q=(5|(1<<4))-32=-11, y[0]=-22
        let mut q6k = [0_u8; 210];
        q6k[0] = 0x05;
        q6k[128] = 0x01;
        q6k[192] = 2;
        q6k[208..210].copy_from_slice(&0x3C00_u16.to_le_bytes());
        dequantize_row_into(GGML_TYPE_Q6_K, &q6k, &mut out256).unwrap();
        assert!((out256[0] - -22.0).abs() < 1e-6);
    }

    #[test]
    fn wordpiece_tokenizer_uses_sentencepiece_word_start_prefixes() {
        let mut vocab = HashMap::new();
        for (tok, id) in [
            ("[UNK]", 100),
            ("[CLS]", 101),
            ("[SEP]", 102),
            ("▁hello", 10),
            ("▁un", 11),
            ("known", 12),
            ("▁!", 13),
            ("▁café", 14),
            ("▁cafe", 15),
        ] {
            vocab.insert(tok.to_string(), id);
        }
        let dummy = TensorInfo {
            dims: vec![1],
            ggml_type: GGML_TYPE_F32,
            byte_start: 0,
            byte_end: 4,
        };
        let embedder = BertEmbedder {
            data: vec![0; 4],
            n_layer: 0,
            n_embd: 1,
            n_ff: 1,
            n_head: 1,
            head_dim: 1,
            max_ctx: 8,
            layer_norm_eps: 1e-12,
            pooling_type: POOLING_CLS,
            vocab,
            cls_token_id: 101,
            sep_token_id: 102,
            unk_token_id: 100,
            token_embd: dummy.clone(),
            position_embd: dummy.clone(),
            token_types: dummy.clone(),
            token_embd_norm_w: dummy.clone(),
            token_embd_norm_b: dummy,
            layers: Vec::new(),
        };

        assert_eq!(
            embedder.tokenize("Hello, unknown! Café"),
            vec![101, 10, 100, 11, 12, 13, 15, 102]
        );
        // Truncates body to max_ctx - 2 = 6 tokens while keeping [CLS] and [SEP].
        assert_eq!(
            embedder.tokenize("hello hello hello hello hello hello hello hello"),
            vec![101, 10, 10, 10, 10, 10, 10, 102]
        );
    }

    #[test]
    fn synthetic_single_layer_bert_gguf_parses_and_embeds() {
        let mut bytes = Vec::new();
        let push_str = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        let push_kv_u32 = |buf: &mut Vec<u8>, k: &str, v: u32| {
            push_str(buf, k);
            buf.extend_from_slice(&4_u32.to_le_bytes());
            buf.extend_from_slice(&v.to_le_bytes());
        };
        let push_kv_str = |buf: &mut Vec<u8>, k: &str, v: &str| {
            push_str(buf, k);
            buf.extend_from_slice(&8_u32.to_le_bytes());
            push_str(buf, v);
        };

        let tensor_specs: Vec<(&str, Vec<u64>, Vec<f32>)> = vec![
            (
                "token_embd.weight",
                vec![2, 4],
                vec![0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.5, 0.5],
            ),
            (
                "position_embd.weight",
                vec![2, 4],
                vec![0.1, 0.2, 0.0, 0.1, 0.1, 0.0, 0.2, 0.1],
            ),
            ("token_types.weight", vec![2, 1], vec![0.0, 0.0]),
            ("token_embd_norm.weight", vec![2], vec![1.0, 1.0]),
            ("token_embd_norm.bias", vec![2], vec![0.0, 0.0]),
            ("blk.0.attn_q.weight", vec![2, 2], vec![1.0, 0.0, 0.0, 1.0]),
            ("blk.0.attn_q.bias", vec![2], vec![0.0, 0.0]),
            ("blk.0.attn_k.weight", vec![2, 2], vec![1.0, 0.0, 0.0, 1.0]),
            ("blk.0.attn_k.bias", vec![2], vec![0.0, 0.0]),
            ("blk.0.attn_v.weight", vec![2, 2], vec![1.0, 0.0, 0.0, 1.0]),
            ("blk.0.attn_v.bias", vec![2], vec![0.0, 0.0]),
            (
                "blk.0.attn_output.weight",
                vec![2, 2],
                vec![1.0, 0.0, 0.0, 1.0],
            ),
            ("blk.0.attn_output.bias", vec![2], vec![0.0, 0.0]),
            ("blk.0.attn_output_norm.weight", vec![2], vec![1.0, 1.0]),
            ("blk.0.attn_output_norm.bias", vec![2], vec![0.0, 0.0]),
            (
                "blk.0.ffn_up.weight",
                vec![2, 4],
                vec![1.0, 0.0, 0.0, 1.0, -1.0, 0.0, 0.0, -1.0],
            ),
            ("blk.0.ffn_up.bias", vec![4], vec![0.0; 4]),
            (
                "blk.0.ffn_down.weight",
                vec![4, 2],
                vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            ),
            ("blk.0.ffn_down.bias", vec![2], vec![0.0, 0.0]),
            ("blk.0.layer_output_norm.weight", vec![2], vec![1.0, 1.0]),
            ("blk.0.layer_output_norm.bias", vec![2], vec![0.0, 0.0]),
        ];

        bytes.extend_from_slice(GGUF_MAGIC);
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&(tensor_specs.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&11_u64.to_le_bytes());

        push_kv_str(&mut bytes, "general.architecture", "bert");
        push_kv_u32(&mut bytes, "bert.block_count", 1);
        push_kv_u32(&mut bytes, "bert.embedding_length", 2);
        push_kv_u32(&mut bytes, "bert.feed_forward_length", 4);
        push_kv_u32(&mut bytes, "bert.attention.head_count", 1);
        push_kv_u32(&mut bytes, "bert.context_length", 4);
        push_kv_u32(&mut bytes, "bert.pooling_type", 2);
        push_kv_u32(&mut bytes, "tokenizer.ggml.cls_token_id", 1);
        push_kv_u32(&mut bytes, "tokenizer.ggml.seperator_token_id", 2);
        push_kv_u32(&mut bytes, "tokenizer.ggml.unknown_token_id", 0);
        push_str(&mut bytes, "tokenizer.ggml.tokens");
        bytes.extend_from_slice(&9_u32.to_le_bytes());
        bytes.extend_from_slice(&8_u32.to_le_bytes());
        bytes.extend_from_slice(&4_u64.to_le_bytes());
        for tok in ["[UNK]", "[CLS]", "[SEP]", "▁hi"] {
            push_str(&mut bytes, tok);
        }

        let mut payload = Vec::new();
        for (name, dims, vals) in &tensor_specs {
            let offset = payload.len() as u64;
            for v in vals {
                payload.extend_from_slice(&v.to_le_bytes());
            }
            push_str(&mut bytes, name);
            bytes.extend_from_slice(&(dims.len() as u32).to_le_bytes());
            for d in dims {
                bytes.extend_from_slice(&d.to_le_bytes());
            }
            bytes.extend_from_slice(&GGML_TYPE_F32.to_le_bytes());
            bytes.extend_from_slice(&offset.to_le_bytes());
        }
        let aligned = align_up(bytes.len(), DEFAULT_ALIGNMENT).unwrap();
        bytes.resize(aligned, 0);
        bytes.extend_from_slice(&payload);

        let embedder = BertEmbedder::from_bytes(bytes).unwrap();
        let vec = embedder.embed("hi").unwrap();
        assert_eq!(vec.len(), 2);
        let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
    }

    #[test]
    #[ignore = "requires local bge-small-en-v1.5-q4_k_m.gguf"]
    fn real_bge_small_gguf_produces_normalized_384d_embeddings_and_semantic_ordering() {
        let appdata = std::env::var("APPDATA").expect("APPDATA not set");
        let model_path = Path::new(&appdata)
            .join("com.glee.desktop")
            .join("resources")
            .join("models")
            .join("bge-small-en-v1.5-q4_k_m.gguf");
        if !model_path.is_file() {
            println!("Skipping: {} not found", model_path.display());
            return;
        }

        let t0 = std::time::Instant::now();
        let embedder = BertEmbedder::load(&model_path).expect("load real BGE-small GGUF");
        let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let s1 = "Elena loves drinking jasmine tea by the fireplace.";
        let s2 = "Her favorite hot drink is jasmine tea.";
        let s3 = "The orbital mechanics of Jupiter's moons.";

        let t1 = std::time::Instant::now();
        let e1 = embedder.embed(s1).unwrap();
        let embed1_ms = t1.elapsed().as_secs_f64() * 1000.0;
        let t2 = std::time::Instant::now();
        let e2 = embedder.embed(s2).unwrap();
        let embed2_ms = t2.elapsed().as_secs_f64() * 1000.0;
        let t3 = std::time::Instant::now();
        let e3 = embedder.embed(s3).unwrap();
        let embed3_ms = t3.elapsed().as_secs_f64() * 1000.0;

        for e in [&e1, &e2, &e3] {
            assert_eq!(e.len(), 384);
            assert!(e.iter().all(|v| v.is_finite()));
            let norm = e.iter().map(|v| v * v).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-5, "norm={norm}");
        }

        let sim_related = cosine(&e1, &e2);
        let sim_unrelated = cosine(&e1, &e3);
        println!(
            "load={load_ms:.1}ms embed=[{embed1_ms:.1}, {embed2_ms:.1}, {embed3_ms:.1}]ms sim_related={sim_related:.6} sim_unrelated={sim_unrelated:.6}"
        );
        println!("tok1={:?}", embedder.tokenize(s1));
        println!("tok2={:?}", embedder.tokenize(s2));
        println!("tok3={:?}", embedder.tokenize(s3));
        println!("e1_head={:?}", &e1[..8]);
        println!("e2_head={:?}", &e2[..8]);
        println!("e3_head={:?}", &e3[..8]);
        assert!(
            sim_related > sim_unrelated + 0.2,
            "expected related ({sim_related}) >> unrelated ({sim_unrelated})"
        );
        if let Ok(ref_path) = std::env::var("GLEE_BGE_REF_JSON") {
            let text = fs::read_to_string(&ref_path).expect("read GLEE_BGE_REF_JSON");
            let parsed: serde_json::Value = serde_json::from_str(&text).expect("parse ref json");
            let ref_vecs = parsed["embeddings"].as_array().expect("embeddings array");
            for (idx, ours) in [&e1, &e2, &e3].iter().enumerate() {
                let expected: Vec<f32> = ref_vecs[idx]
                    .as_array()
                    .expect("ref vector")
                    .iter()
                    .map(|v| v.as_f64().expect("float") as f32)
                    .collect();
                let cos = cosine(ours, &expected);
                println!("ref_cos[{idx}]={cos:.6}");
                assert!(cos >= 0.999, "ref_cos[{idx}]={cos} < 0.999");
            }
        }
    }
}
