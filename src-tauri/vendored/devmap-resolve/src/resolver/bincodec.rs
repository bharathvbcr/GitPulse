//! Compact, deterministic, streaming pure-Rust binary `serde` serializer and
//! deserializer for generation-bound resolver and resolution reuse snapshots.
//!
//! Uses a per-stream field-name intern table so struct field names are encoded
//! once per stream and referenced by compact varint IDs thereafter, supporting
//! `#[serde(skip_serializing_if)]` and `#[serde(default)]` with minimal byte
//! overhead and zero intermediate full-buffer allocations.

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
};

/// Maximum single allocation hint when pre-sizing containers from untrusted bytes.
const MAX_PREALLOC_ELEMS: usize = 1 << 20;
const IO_BUF_SIZE: usize = 64 * 1024;
/// Wire format version for the custom binary serde codec.
pub const BINCODEC_FORMAT_VERSION: u32 = 1;
const MAX_HEADER_FIELD_BYTES: usize = 256;

/// Write a versioned sidecar header binding the stream to `magic`,
/// [`BINCODEC_FORMAT_VERSION`], `EXTRACTION_SCHEMA_VERSION`,
/// `RESOLUTION_REUSE_EPOCH`, and `ANALYZER_VERSION`.
pub fn write_sidecar_header<W: Write>(writer: &mut W, magic: &[u8; 8]) -> Result<(), String> {
    write_sidecar_header_with(
        writer,
        magic,
        BINCODEC_FORMAT_VERSION,
        devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
        super::RESOLUTION_REUSE_EPOCH,
        devmap_extract::cache::ANALYZER_VERSION,
    )
}

fn write_sidecar_header_with<W: Write>(
    writer: &mut W,
    magic: &[u8; 8],
    codec_version: u32,
    extraction_schema_version: &str,
    resolution_reuse_epoch: &str,
    analyzer_version: &str,
) -> Result<(), String> {
    writer
        .write_all(magic)
        .map_err(|e| format!("write sidecar magic: {e}"))?;
    writer
        .write_all(&codec_version.to_le_bytes())
        .map_err(|e| format!("write sidecar codec version: {e}"))?;
    for (label, value) in [
        ("extraction_schema_version", extraction_schema_version),
        ("resolution_reuse_epoch", resolution_reuse_epoch),
        ("analyzer_version", analyzer_version),
    ] {
        let len = u16::try_from(value.len())
            .map_err(|_| format!("sidecar header {label} exceeds u16 length"))?;
        writer
            .write_all(&len.to_le_bytes())
            .map_err(|e| format!("write sidecar {label} length: {e}"))?;
        writer
            .write_all(value.as_bytes())
            .map_err(|e| format!("write sidecar {label}: {e}"))?;
    }
    Ok(())
}

/// Verify a versioned sidecar header written by [`write_sidecar_header`].
/// Rejects any mismatch in `magic`, [`BINCODEC_FORMAT_VERSION`],
/// `EXTRACTION_SCHEMA_VERSION`, `RESOLUTION_REUSE_EPOCH`, or `ANALYZER_VERSION`.
pub fn verify_sidecar_header<R: Read>(
    reader: &mut R,
    expected_magic: &[u8; 8],
) -> Result<(), String> {
    let mut magic = [0u8; 8];
    reader
        .read_exact(&mut magic)
        .map_err(|e| format!("read sidecar header magic: {e}"))?;
    if &magic != expected_magic {
        return Err("invalid sidecar header magic".to_string());
    }
    let mut ver_bytes = [0u8; 4];
    reader
        .read_exact(&mut ver_bytes)
        .map_err(|e| format!("read sidecar codec version: {e}"))?;
    let codec_version = u32::from_le_bytes(ver_bytes);
    if codec_version != BINCODEC_FORMAT_VERSION {
        return Err(format!(
            "sidecar codec version mismatch: found {codec_version}, expected {BINCODEC_FORMAT_VERSION}"
        ));
    }
    for (label, expected) in [
        (
            "extraction_schema_version",
            devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
        ),
        ("resolution_reuse_epoch", super::RESOLUTION_REUSE_EPOCH),
        ("analyzer_version", devmap_extract::cache::ANALYZER_VERSION),
    ] {
        let mut len_bytes = [0u8; 2];
        reader
            .read_exact(&mut len_bytes)
            .map_err(|e| format!("read sidecar {label} length: {e}"))?;
        let len = usize::from(u16::from_le_bytes(len_bytes));
        if len > MAX_HEADER_FIELD_BYTES {
            return Err(format!("sidecar {label} length {len} exceeds cap"));
        }
        let mut field_bytes = vec![0u8; len];
        reader
            .read_exact(&mut field_bytes)
            .map_err(|e| format!("read sidecar {label}: {e}"))?;
        let found = String::from_utf8(field_bytes)
            .map_err(|e| format!("sidecar {label} invalid utf-8: {e}"))?;
        if found != expected {
            return Err(format!(
                "sidecar {label} mismatch: found {found:?}, expected {expected:?}"
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct CodecError(String);

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CodecError {}

impl ser::Error for CodecError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

impl de::Error for CodecError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

pub type CodecResult<T> = Result<T, CodecError>;

pub fn to_writer<W: Write, T: Serialize + ?Sized>(writer: W, value: &T) -> CodecResult<()> {
    let mut ser = BinSerializer::new(writer);
    value.serialize(&mut ser)?;
    ser.flush()
}

pub fn from_reader<R: Read, T: DeserializeOwned>(reader: R) -> CodecResult<T> {
    let mut de = BinDeserializer::new(reader);
    let val = T::deserialize(&mut de)?;
    if de.has_remaining()? {
        return Err(CodecError(
            "trailing byte(s) after decoded value".to_string(),
        ));
    }
    Ok(val)
}

pub fn to_bytes<T: Serialize + ?Sized>(value: &T) -> CodecResult<Vec<u8>> {
    let mut out = Vec::new();
    to_writer(&mut out, value)?;
    Ok(out)
}

pub fn from_bytes<T: DeserializeOwned>(bytes: &[u8]) -> CodecResult<T> {
    from_reader(bytes)
}

struct BinSerializer<W: Write> {
    writer: W,
    buf: Vec<u8>,
    field_ids: HashMap<&'static str, u32>,
    next_field_id: u32,
}

impl<W: Write> BinSerializer<W> {
    fn new(writer: W) -> Self {
        Self {
            writer,
            buf: Vec::with_capacity(IO_BUF_SIZE),
            field_ids: HashMap::with_capacity(256),
            next_field_id: 1,
        }
    }

    #[inline]
    fn maybe_flush(&mut self) -> CodecResult<()> {
        if self.buf.len() >= IO_BUF_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> CodecResult<()> {
        if !self.buf.is_empty() {
            self.writer
                .write_all(&self.buf)
                .map_err(|e| CodecError(format!("write failed: {e}")))?;
            self.buf.clear();
        }
        Ok(())
    }

    #[inline]
    fn push_byte(&mut self, b: u8) -> CodecResult<()> {
        self.buf.push(b);
        self.maybe_flush()
    }

    #[inline]
    fn push_slice(&mut self, bytes: &[u8]) -> CodecResult<()> {
        if bytes.len() >= IO_BUF_SIZE {
            self.flush()?;
            self.writer
                .write_all(bytes)
                .map_err(|e| CodecError(format!("write failed: {e}")))?;
            return Ok(());
        }
        if self.buf.len() + bytes.len() > IO_BUF_SIZE {
            self.flush()?;
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    #[inline]
    fn write_varint(&mut self, mut v: u64) -> CodecResult<()> {
        while v >= 0x80 {
            self.buf.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
        self.maybe_flush()
    }

    #[inline]
    fn write_len(&mut self, len: usize) -> CodecResult<()> {
        let len_u64 =
            u64::try_from(len).map_err(|_| CodecError("length exceeds u64".to_string()))?;
        self.write_varint(len_u64)
    }

    #[inline]
    fn write_field_name(&mut self, key: &'static str) -> CodecResult<()> {
        if let Some(&id) = self.field_ids.get(key) {
            self.write_varint(u64::from(id))
        } else {
            let id = self.next_field_id;
            self.next_field_id = self
                .next_field_id
                .checked_add(1)
                .ok_or_else(|| CodecError("field intern table overflow".to_string()))?;
            self.field_ids.insert(key, id);
            self.write_varint(0)?;
            self.write_len(key.len())?;
            self.push_slice(key.as_bytes())
        }
    }
}

impl<W: Write> ser::Serializer for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn serialize_bool(self, v: bool) -> CodecResult<()> {
        self.push_byte(u8::from(v))
    }

    fn serialize_i8(self, v: i8) -> CodecResult<()> {
        self.push_byte(v as u8)
    }

    fn serialize_i16(self, v: i16) -> CodecResult<()> {
        self.push_slice(&v.to_le_bytes())
    }

    fn serialize_i32(self, v: i32) -> CodecResult<()> {
        self.push_slice(&v.to_le_bytes())
    }

    fn serialize_i64(self, v: i64) -> CodecResult<()> {
        self.push_slice(&v.to_le_bytes())
    }

    fn serialize_u8(self, v: u8) -> CodecResult<()> {
        self.push_byte(v)
    }

    fn serialize_u16(self, v: u16) -> CodecResult<()> {
        self.push_slice(&v.to_le_bytes())
    }

    fn serialize_u32(self, v: u32) -> CodecResult<()> {
        self.write_varint(u64::from(v))
    }

    fn serialize_u64(self, v: u64) -> CodecResult<()> {
        self.write_varint(v)
    }

    fn serialize_f32(self, v: f32) -> CodecResult<()> {
        self.push_slice(&v.to_le_bytes())
    }

    fn serialize_f64(self, v: f64) -> CodecResult<()> {
        self.push_slice(&v.to_le_bytes())
    }

    fn serialize_char(self, v: char) -> CodecResult<()> {
        self.write_varint(u64::from(v as u32))
    }

    fn serialize_str(self, v: &str) -> CodecResult<()> {
        self.write_len(v.len())?;
        self.push_slice(v.as_bytes())
    }

    fn serialize_bytes(self, v: &[u8]) -> CodecResult<()> {
        self.write_len(v.len())?;
        self.push_slice(v)
    }

    fn serialize_none(self) -> CodecResult<()> {
        self.push_byte(0)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> CodecResult<()> {
        self.push_byte(1)?;
        value.serialize(self)
    }

    fn serialize_unit(self) -> CodecResult<()> {
        Ok(())
    }

    fn serialize_unit_struct(self, _name: &'static str) -> CodecResult<()> {
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
    ) -> CodecResult<()> {
        self.write_varint(u64::from(variant_index))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> CodecResult<()> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        value: &T,
    ) -> CodecResult<()> {
        self.write_varint(u64::from(variant_index))?;
        value.serialize(self)
    }

    fn serialize_seq(self, len: Option<usize>) -> CodecResult<Self::SerializeSeq> {
        let len = len.ok_or_else(|| CodecError("sequence length must be known".to_string()))?;
        self.write_len(len)?;
        Ok(self)
    }

    fn serialize_tuple(self, _len: usize) -> CodecResult<Self::SerializeTuple> {
        Ok(self)
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> CodecResult<Self::SerializeTupleStruct> {
        Ok(self)
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> CodecResult<Self::SerializeTupleVariant> {
        self.write_varint(u64::from(variant_index))?;
        Ok(self)
    }

    fn serialize_map(self, len: Option<usize>) -> CodecResult<Self::SerializeMap> {
        let len = len.ok_or_else(|| CodecError("map length must be known".to_string()))?;
        self.write_len(len)?;
        Ok(self)
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> CodecResult<Self::SerializeStruct> {
        self.write_len(len)?;
        Ok(self)
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        len: usize,
    ) -> CodecResult<Self::SerializeStructVariant> {
        self.write_varint(u64::from(variant_index))?;
        self.write_len(len)?;
        Ok(self)
    }
}

impl<W: Write> SerializeSeq for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> CodecResult<()> {
        value.serialize(&mut **self)
    }

    fn end(self) -> CodecResult<()> {
        Ok(())
    }
}

impl<W: Write> SerializeTuple for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> CodecResult<()> {
        value.serialize(&mut **self)
    }

    fn end(self) -> CodecResult<()> {
        Ok(())
    }
}

impl<W: Write> SerializeTupleStruct for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> CodecResult<()> {
        value.serialize(&mut **self)
    }

    fn end(self) -> CodecResult<()> {
        Ok(())
    }
}

impl<W: Write> SerializeTupleVariant for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> CodecResult<()> {
        value.serialize(&mut **self)
    }

    fn end(self) -> CodecResult<()> {
        Ok(())
    }
}

impl<W: Write> SerializeMap for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> CodecResult<()> {
        key.serialize(&mut **self)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> CodecResult<()> {
        value.serialize(&mut **self)
    }

    fn end(self) -> CodecResult<()> {
        Ok(())
    }
}

impl<W: Write> SerializeStruct for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> CodecResult<()> {
        self.write_field_name(key)?;
        value.serialize(&mut **self)
    }

    fn end(self) -> CodecResult<()> {
        Ok(())
    }
}

impl<W: Write> SerializeStructVariant for &mut BinSerializer<W> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> CodecResult<()> {
        self.write_field_name(key)?;
        value.serialize(&mut **self)
    }

    fn end(self) -> CodecResult<()> {
        Ok(())
    }
}

struct BinDeserializer<R: Read> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
    field_names: Vec<String>,
    scratch: Vec<u8>,
}

impl<R: Read> BinDeserializer<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buf: vec![0u8; IO_BUF_SIZE],
            pos: 0,
            filled: 0,
            field_names: Vec::with_capacity(256),
            scratch: Vec::with_capacity(256),
        }
    }

    fn refill(&mut self) -> CodecResult<usize> {
        self.pos = 0;
        self.filled = 0;
        loop {
            match self.reader.read(&mut self.buf) {
                Ok(n) => {
                    self.filled = n;
                    return Ok(n);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(CodecError(format!("read failed: {e}"))),
            }
        }
    }

    fn has_remaining(&mut self) -> CodecResult<bool> {
        if self.pos < self.filled {
            return Ok(true);
        }
        Ok(self.refill()? > 0)
    }

    #[inline]
    fn read_u8(&mut self) -> CodecResult<u8> {
        if self.pos < self.filled {
            let b = self.buf[self.pos];
            self.pos += 1;
            return Ok(b);
        }
        if self.refill()? == 0 {
            return Err(CodecError("unexpected EOF".to_string()));
        }
        let b = self.buf[0];
        self.pos = 1;
        Ok(b)
    }

    #[inline]
    fn read_exact_into(&mut self, mut dst: &mut [u8]) -> CodecResult<()> {
        while !dst.is_empty() {
            let avail = self.filled - self.pos;
            if avail > 0 {
                let take = avail.min(dst.len());
                dst[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
                self.pos += take;
                dst = &mut dst[take..];
            } else if dst.len() >= IO_BUF_SIZE {
                self.reader
                    .read_exact(dst)
                    .map_err(|e| CodecError(format!("unexpected EOF: {e}")))?;
                return Ok(());
            } else if self.refill()? == 0 {
                return Err(CodecError("unexpected EOF".to_string()));
            }
        }
        Ok(())
    }

    #[inline]
    fn read_array<const N: usize>(&mut self) -> CodecResult<[u8; N]> {
        let mut out = [0u8; N];
        if self.filled - self.pos >= N {
            out.copy_from_slice(&self.buf[self.pos..self.pos + N]);
            self.pos += N;
            return Ok(out);
        }
        self.read_exact_into(&mut out)?;
        Ok(out)
    }

    #[inline]
    fn read_varint(&mut self) -> CodecResult<u64> {
        let mut out = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let b = self.read_u8()?;
            out |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
        }
        Err(CodecError("varint overflow".to_string()))
    }

    #[inline]
    fn read_len(&mut self) -> CodecResult<usize> {
        let raw = self.read_varint()?;
        usize::try_from(raw).map_err(|_| CodecError("length exceeds usize".to_string()))
    }

    fn read_string(&mut self) -> CodecResult<String> {
        let len = self.read_len()?;
        let mut bytes = vec![0u8; len];
        self.read_exact_into(&mut bytes)?;
        String::from_utf8(bytes).map_err(|e| CodecError(format!("invalid UTF-8: {e}")))
    }

    fn read_field_name_index(&mut self) -> CodecResult<usize> {
        let tag = self.read_varint()?;
        if tag == 0 {
            let s = self.read_string()?;
            let idx = self.field_names.len();
            self.field_names.push(s);
            Ok(idx)
        } else {
            let idx = usize::try_from(tag - 1)
                .map_err(|_| CodecError("field id exceeds usize".to_string()))?;
            if idx >= self.field_names.len() {
                return Err(CodecError(format!(
                    "unknown field id {tag} (table len {})",
                    self.field_names.len()
                )));
            }
            Ok(idx)
        }
    }
}

impl<'de, R: Read> de::Deserializer<'de> for &mut BinDeserializer<R> {
    type Error = CodecError;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> CodecResult<V::Value> {
        Err(CodecError("deserialize_any is not supported".to_string()))
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        match self.read_u8()? {
            0 => visitor.visit_bool(false),
            1 => visitor.visit_bool(true),
            other => Err(CodecError(format!("invalid bool byte {other}"))),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_i8(self.read_u8()? as i8)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_i16(i16::from_le_bytes(self.read_array::<2>()?))
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_i32(i32::from_le_bytes(self.read_array::<4>()?))
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_i64(i64::from_le_bytes(self.read_array::<8>()?))
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_u8(self.read_u8()?)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_u16(u16::from_le_bytes(self.read_array::<2>()?))
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        let raw = self.read_varint()?;
        let val = u32::try_from(raw).map_err(|_| CodecError("u32 overflow".to_string()))?;
        visitor.visit_u32(val)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_u64(self.read_varint()?)
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_f32(f32::from_le_bytes(self.read_array::<4>()?))
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_f64(f64::from_le_bytes(self.read_array::<8>()?))
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        let raw = self.read_varint()?;
        let code = u32::try_from(raw).map_err(|_| CodecError("char overflow".to_string()))?;
        let ch = char::from_u32(code).ok_or_else(|| CodecError("invalid char".to_string()))?;
        visitor.visit_char(ch)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        let len = self.read_len()?;
        self.scratch.resize(len, 0);
        let mut buf = std::mem::take(&mut self.scratch);
        let res = self.read_exact_into(&mut buf);
        if let Err(e) = res {
            self.scratch = buf;
            return Err(e);
        }
        let s = match std::str::from_utf8(&buf) {
            Ok(s) => visitor.visit_str(s),
            Err(e) => Err(CodecError(format!("invalid UTF-8: {e}"))),
        };
        self.scratch = buf;
        s
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_string(self.read_string()?)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        let len = self.read_len()?;
        let mut bytes = vec![0u8; len];
        self.read_exact_into(&mut bytes)?;
        visitor.visit_byte_buf(bytes)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        match self.read_u8()? {
            0 => visitor.visit_none(),
            1 => visitor.visit_some(self),
            other => Err(CodecError(format!("invalid option tag {other}"))),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> CodecResult<V::Value> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> CodecResult<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        let len = self.read_len()?;
        visitor.visit_seq(FixedSeqAccess {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, len: usize, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_seq(FixedSeqAccess {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> CodecResult<V::Value> {
        visitor.visit_seq(FixedSeqAccess {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        let len = self.read_len()?;
        visitor.visit_map(FixedMapAccess {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> CodecResult<V::Value> {
        let len = self.read_len()?;
        visitor.visit_map(StructFieldMapAccess {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> CodecResult<V::Value> {
        visitor.visit_enum(BinEnumAccess { de: self })
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        let raw = self.read_varint()?;
        let idx =
            u32::try_from(raw).map_err(|_| CodecError("variant index overflow".to_string()))?;
        visitor.visit_u32(idx)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, _visitor: V) -> CodecResult<V::Value> {
        Err(CodecError("ignored fields are not supported".to_string()))
    }
}

struct FixedSeqAccess<'a, R: Read> {
    de: &'a mut BinDeserializer<R>,
    remaining: usize,
}

impl<'de, 'a, R: Read> SeqAccess<'de> for FixedSeqAccess<'a, R> {
    type Error = CodecError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> CodecResult<Option<T::Value>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining.min(MAX_PREALLOC_ELEMS))
    }
}

struct FixedMapAccess<'a, R: Read> {
    de: &'a mut BinDeserializer<R>,
    remaining: usize,
}

impl<'de, 'a, R: Read> MapAccess<'de> for FixedMapAccess<'a, R> {
    type Error = CodecError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> CodecResult<Option<K::Value>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> CodecResult<V::Value> {
        seed.deserialize(&mut *self.de)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining.min(MAX_PREALLOC_ELEMS))
    }
}

struct StructFieldMapAccess<'a, R: Read> {
    de: &'a mut BinDeserializer<R>,
    remaining: usize,
}

impl<'de, 'a, R: Read> MapAccess<'de> for StructFieldMapAccess<'a, R> {
    type Error = CodecError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> CodecResult<Option<K::Value>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        let idx = self.de.read_field_name_index()?;
        let key = self.de.field_names[idx].as_str();
        seed.deserialize(StrFieldKeyDe(key)).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> CodecResult<V::Value> {
        seed.deserialize(&mut *self.de)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining.min(MAX_PREALLOC_ELEMS))
    }
}

struct StrFieldKeyDe<'a>(&'a str);

impl<'de, 'a> de::Deserializer<'de> for StrFieldKeyDe<'a> {
    type Error = CodecError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_str(self.0)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_str(self.0)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_str(self.0)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map struct
        enum ignored_any
    }
}

struct BinEnumAccess<'a, R: Read> {
    de: &'a mut BinDeserializer<R>,
}

impl<'de, 'a, R: Read> EnumAccess<'de> for BinEnumAccess<'a, R> {
    type Error = CodecError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> CodecResult<(V::Value, Self::Variant)> {
        let val = seed.deserialize(&mut *self.de)?;
        Ok((val, self))
    }
}

impl<'de, 'a, R: Read> VariantAccess<'de> for BinEnumAccess<'a, R> {
    type Error = CodecError;

    fn unit_variant(self) -> CodecResult<()> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> CodecResult<T::Value> {
        seed.deserialize(&mut *self.de)
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> CodecResult<V::Value> {
        visitor.visit_seq(FixedSeqAccess {
            de: self.de,
            remaining: len,
        })
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> CodecResult<V::Value> {
        let len = self.de.read_len()?;
        visitor.visit_map(StructFieldMapAccess {
            de: self.de,
            remaining: len,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use serde::{Deserialize, Serialize};

    use super::*;

    /// Stored blobs name a `Resolution` by position, so a variant added before
    /// the last one stored would make them decode as something else.
    #[test]
    fn stored_resolution_variants_keep_their_positions() {
        use crate::model::Resolution;

        let namespaced = Resolution::UniqueNamespaced {
            target_symbol: "s".into(),
            target_file: "f".into(),
        };
        let scip = Resolution::Scip {
            target_symbol: "s".into(),
            target_file: "f".into(),
            indexer: "i".into(),
            indexer_version: "v".into(),
        };
        assert_eq!(to_bytes(&namespaced).unwrap()[0], 12);
        assert_eq!(to_bytes(&scip).unwrap()[0], 13);
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum SampleEnum {
        Unit,
        Newtype(u32),
        Tuple(String, i64),
        Struct { flag: bool, score: f64 },
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        map: BTreeMap<(String, u32), Vec<Arc<str>>>,
        opt_some: Option<SampleEnum>,
        opt_none: Option<SampleEnum>,
        items: Vec<SampleEnum>,
    }

    #[test]
    fn round_trips_complex_nested_types() {
        let mut map = BTreeMap::new();
        map.insert(
            ("alpha".to_string(), 7),
            vec![Arc::<str>::from("one"), Arc::<str>::from("two")],
        );
        let input = Sample {
            map,
            opt_some: Some(SampleEnum::Struct {
                flag: true,
                score: 0.75,
            }),
            opt_none: None,
            items: vec![
                SampleEnum::Unit,
                SampleEnum::Newtype(42),
                SampleEnum::Tuple("hi".to_string(), -99),
            ],
        };
        let bytes = to_bytes(&input).unwrap();
        let decoded: Sample = from_bytes(&bytes).unwrap();
        assert_eq!(decoded, input);
    }

    #[test]
    fn sidecar_header_rejects_extraction_schema_epoch_analyzer_or_codec_mismatch() {
        let magic = b"DMTEST01";
        let mut valid = Vec::new();
        write_sidecar_header(&mut valid, magic).unwrap();
        verify_sidecar_header(&mut valid.as_slice(), magic).unwrap();

        // Wrong magic
        assert!(verify_sidecar_header(&mut valid.as_slice(), b"DMTEST99").is_err());

        // Wrong codec version
        let mut bad_codec = Vec::new();
        write_sidecar_header_with(
            &mut bad_codec,
            magic,
            BINCODEC_FORMAT_VERSION + 1,
            devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
            super::super::RESOLUTION_REUSE_EPOCH,
            devmap_extract::cache::ANALYZER_VERSION,
        )
        .unwrap();
        let err = verify_sidecar_header(&mut bad_codec.as_slice(), magic).unwrap_err();
        assert!(
            err.contains("codec version mismatch"),
            "unexpected err: {err}"
        );

        // Wrong EXTRACTION_SCHEMA_VERSION
        let mut bad_extract = Vec::new();
        write_sidecar_header_with(
            &mut bad_extract,
            magic,
            BINCODEC_FORMAT_VERSION,
            "0",
            super::super::RESOLUTION_REUSE_EPOCH,
            devmap_extract::cache::ANALYZER_VERSION,
        )
        .unwrap();
        let err = verify_sidecar_header(&mut bad_extract.as_slice(), magic).unwrap_err();
        assert!(
            err.contains("extraction_schema_version mismatch"),
            "unexpected err: {err}"
        );

        // Wrong RESOLUTION_REUSE_EPOCH
        let mut bad_epoch = Vec::new();
        write_sidecar_header_with(
            &mut bad_epoch,
            magic,
            BINCODEC_FORMAT_VERSION,
            devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
            "0",
            devmap_extract::cache::ANALYZER_VERSION,
        )
        .unwrap();
        let err = verify_sidecar_header(&mut bad_epoch.as_slice(), magic).unwrap_err();
        assert!(
            err.contains("resolution_reuse_epoch mismatch"),
            "unexpected err: {err}"
        );

        // Wrong ANALYZER_VERSION
        let mut bad_analyzer = Vec::new();
        write_sidecar_header_with(
            &mut bad_analyzer,
            magic,
            BINCODEC_FORMAT_VERSION,
            devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
            super::super::RESOLUTION_REUSE_EPOCH,
            "0.0.0-other",
        )
        .unwrap();
        let err = verify_sidecar_header(&mut bad_analyzer.as_slice(), magic).unwrap_err();
        assert!(
            err.contains("analyzer_version mismatch"),
            "unexpected err: {err}"
        );
    }
}
