// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! 3D models as plain triangles for a viewer: GLB, binary STL, binary PLY,
//! Quake II and III models, and 3D Studio.
//!
//! [`probe`] is the one place that says whether a file can be decoded.
//! [`can_decode`] is its answer and [`decode`] starts from the same one, so a
//! preview is refused before it is offered whenever the headers already show
//! that the shape would be missing or wrong.

use super::{field, Source};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Most triangles decoded: 168 MB of output.
const MAX_TRIANGLES: u64 = 2_000_000;
const ENDS_EARLY: &str = "The file ends before the model does.";
const DAMAGED: &str = "The model file is damaged.";
const NO_SURFACES: &str = "The model has no surfaces to show.";
const TOO_LARGE: &str = "The model has too many triangles to preview.";
/// What one GLB may ask for: triangles, each counted again for every shape, set
/// of joints and list that has to be searched, and the lookups around them.
const MAX_WORK: usize = 4_000_000;
/// Nodes in one GLB, drawn or not: each one is given a place.
const MAX_NODES: usize = 100_000;
/// A GLB description longer than this is read one file at a time. Parsing it
/// costs many times its size, and file inspection runs outside the gate the
/// previews pass.
const LARGE_DESCRIPTION: usize = 64 * 1024;
/// Parts drawn, counting each node that shares a mesh.
const MAX_DRAWS: usize = 100_000;
const TOO_MANY_PARTS: &str = "The model has too many parts to preview.";
const WHITE: [u8; 4] = [255; 4];

/// Triangles with nothing shared between them, wound counter-clockwise when
/// seen from outside. Every vertex is finite and every normal has length one.
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    /// `x y z` for each vertex, nine numbers for each triangle.
    pub positions: Vec<f32>,
    /// Laid out like `positions`; flat when the file has none.
    pub normals: Vec<f32>,
    /// Straight-alpha sRGB for each vertex; white when the file has none.
    pub colors: Vec<u8>,
    /// The format points up along Z rather than Y.
    pub z_up: bool,
}

/// Whether [`decode`] accepts what the headers of this file say.
pub(super) fn can_decode(src: &mut Source, ext: &str) -> bool {
    matches!(probe(src, ext), Some(Ok(_)))
}

/// Decodes a model for display. The error is a sentence for the person looking.
pub fn decode(bytes: &[u8], ext: &str) -> Result<Mesh, String> {
    let mut reader = std::io::Cursor::new(bytes);
    let mut src = Source::new(&mut reader).map_err(|_| "The file cannot be read.")?;
    let plan = probe(&mut src, ext).ok_or("This model format cannot be previewed.")??;
    let mesh = match plan {
        Plan::Glb(glb) => decode_glb(bytes, &glb)?,
        Plan::Stl { triangles } => decode_stl(bytes, triangles)?,
        Plan::Ply(ply) => decode_ply(bytes, &ply)?,
        Plan::Md2(md2) => decode_md2(bytes, &md2)?,
        Plan::Md3(surfaces) => decode_md3(bytes, &surfaces)?,
        Plan::Studio(studio) => decode_studio(bytes, &studio)?,
    };
    if mesh.positions.is_empty() {
        return Err(NO_SURFACES.into());
    }
    Ok(mesh)
}

/// How to decode a file whose headers hold together.
enum Plan {
    Glb(Glb),
    Stl { triangles: usize },
    Ply(Ply),
    Md2(Md2),
    Md3(Vec<Md3Surface>),
    Studio(Studio),
}

/// `None` for a file that is not one of these formats. Each one is settled by
/// its content, so the extension has no say.
fn probe(src: &mut Source, _ext: &str) -> Option<Result<Plan, String>> {
    let head = src.head().to_vec();
    if head.starts_with(b"glTF") {
        return Some(probe_glb(src, &head).map(Plan::Glb));
    }
    if head.starts_with(b"ply\n") || head.starts_with(b"ply\r") {
        return Some(probe_ply(src).map(Plan::Ply));
    }
    if head.starts_with(b"IDP2") {
        return Some(probe_md2(src, &head).map(Plan::Md2));
    }
    if head.starts_with(b"IDP3") {
        return Some(probe_md3(src, &head).map(Plan::Md3));
    }
    if is_studio(src, &head) {
        return Some(probe_studio(src).map(Plan::Studio));
    }
    probe_stl(src, &head)
}

/// Checked before anything is allocated for the triangles.
fn check_triangles(count: u64) -> Result<(), String> {
    match count {
        0 => Err(NO_SURFACES.into()),
        1..=MAX_TRIANGLES => Ok(()),
        _ => Err(TOO_LARGE.into()),
    }
}

/// `count` records of `size` bytes from `at` are all in a file of `len` bytes;
/// answers with `at` as an index.
fn check_span(at: u64, count: u64, size: u64, len: u64) -> Result<usize, String> {
    let end = count.checked_mul(size).and_then(|n| n.checked_add(at));
    match (end, usize::try_from(at)) {
        (Some(end), Ok(at)) if end <= len => Ok(at),
        _ => Err(ENDS_EARLY.into()),
    }
}

/// `base + index * size`, or `None` when that is no address.
fn nth(base: usize, index: usize, size: usize) -> Option<usize> {
    index.checked_mul(size)?.checked_add(base)
}

fn f32le(bytes: &[u8], at: usize) -> Option<f32> {
    field::u32le(bytes, at).map(f32::from_bits)
}

fn vec3le(bytes: &[u8], at: usize) -> Option<[f32; 3]> {
    let raw: &[u8; 12] = bytes.get(at..at.checked_add(12)?)?.try_into().ok()?;
    let [a, b, c, d, e, f, g, h, i, j, k, l] = *raw;
    Some([
        f32::from_le_bytes([a, b, c, d]),
        f32::from_le_bytes([e, f, g, h]),
        f32::from_le_bytes([i, j, k, l]),
    ])
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `None` for a vector without a direction.
fn unit(v: [f64; 3]) -> Option<[f32; 3]> {
    let square = dot(v, v);
    if (1.0e-200..1.0e200).contains(&square) {
        let scale = square.sqrt().recip();
        return Some(v.map(|c| (c * scale) as f32));
    }
    // Scaled first, so that very small and very large models keep theirs.
    let most = v.iter().fold(0.0f64, |most, c| most.max(c.abs()));
    if most == 0.0 || !v.iter().all(|c| c.is_finite()) {
        return None;
    }
    let v = v.map(|c| c / most);
    let length = dot(v, v).sqrt();
    Some(v.map(|c| (c / length) as f32))
}

/// Twice the area, along the side the triangle faces.
fn facing(p: &[[f32; 3]; 3]) -> [f64; 3] {
    let [a, b, c] = p.map(|v| v.map(f64::from));
    let side = |to: [f64; 3]| [to[0] - a[0], to[1] - a[1], to[2] - a[2]];
    cross(side(b), side(c))
}

impl Mesh {
    /// Room for `triangles`, which has passed [`check_triangles`].
    fn new(triangles: usize, z_up: bool) -> Self {
        let vertices = triangles.min(MAX_TRIANGLES as usize) * 3;
        Self {
            positions: Vec::with_capacity(vertices * 3),
            normals: Vec::with_capacity(vertices * 3),
            colors: Vec::with_capacity(vertices * 4),
            z_up,
        }
    }

    /// Leaves out a triangle with a corner that is nowhere. A normal without a
    /// direction is replaced by the one the triangle has.
    fn push(&mut self, p: [[f32; 3]; 3], normals: Option<[[f64; 3]; 3]>, colors: [[u8; 4]; 3]) {
        if !p.iter().flatten().all(|c| c.is_finite()) {
            return;
        }
        let given = normals.map_or([None; 3], |n| n.map(unit));
        let flat = if given.contains(&None) {
            unit(facing(&p)).unwrap_or([0.0, 0.0, 1.0])
        } else {
            [0.0; 3]
        };
        let normals = given.map(|normal| normal.unwrap_or(flat));
        self.positions.extend_from_slice(p.as_flattened());
        self.normals.extend_from_slice(normals.as_flattened());
        self.colors.extend_from_slice(colors.as_flattened());
    }
}

/// A number as binary PLY and glTF store it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Scalar {
    fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn is_integer(self) -> bool {
        !matches!(self, Self::F32 | Self::F64)
    }

    /// Every one of these fits in an `f64` exactly.
    fn read(self, bytes: &[u8], at: usize, big: bool) -> Option<f64> {
        let short = || {
            if big {
                field::u16be(bytes, at)
            } else {
                field::u16le(bytes, at)
            }
        };
        let long = || {
            if big {
                field::u32be(bytes, at)
            } else {
                field::u32le(bytes, at)
            }
        };
        Some(match self {
            Self::I8 => f64::from(bytes.get(at)?.cast_signed()),
            Self::U8 => f64::from(*bytes.get(at)?),
            Self::I16 => f64::from(short()?.cast_signed()),
            Self::U16 => f64::from(short()?),
            Self::I32 => f64::from(long()?.cast_signed()),
            Self::U32 => f64::from(long()?),
            Self::F32 => f64::from(f32::from_bits(long()?)),
            Self::F64 if big => f64::from_bits(field::u64be(bytes, at)?),
            Self::F64 => f64::from_bits(field::u64le(bytes, at)?),
        })
    }
}

// ---- STL ----

/// Binary STL has no signature, but its length follows from its triangle count.
fn probe_stl(src: &Source, head: &[u8]) -> Option<Result<Plan, String>> {
    let count = field::u32le(head, 80)?;
    if count == 0 || src.len() != 84 + 50 * u64::from(count) {
        return None;
    }
    // The corners only: some exporters write a NaN normal for an empty facet.
    if !(3..12).all(|i| f32le(head, 84 + i * 4).is_some_and(f32::is_finite)) {
        return None;
    }
    Some(check_triangles(u64::from(count)).and_then(|()| {
        let triangles = usize::try_from(count).map_err(|_| TOO_LARGE)?;
        Ok(Plan::Stl { triangles })
    }))
}

/// The stored normal repeats what the corners say, and exporters often leave
/// it empty or wrong, so only a triangle without an area uses it. The two
/// spare bytes hold colours under rival conventions and are not shown.
fn decode_stl(bytes: &[u8], triangles: usize) -> Result<Mesh, String> {
    let facets = bytes.get(84..).ok_or(ENDS_EARLY)?;
    let mut mesh = Mesh::new(triangles, true);
    for facet in facets.as_chunks::<50>().0.iter().take(triangles) {
        let at = |at| vec3le(facet, at).ok_or(ENDS_EARLY);
        let p = [at(12)?, at(24)?, at(36)?];
        let stored = at(0)?.map(f64::from);
        let normal = unit(facing(&p)).map_or(stored, |n| n.map(f64::from));
        mesh.push(p, Some([normal; 3]), [WHITE; 3]);
    }
    Ok(mesh)
}

// ---- PLY ----

struct Ply {
    big: bool,
    elements: Vec<PlyElement>,
    /// Where the data starts.
    at: usize,
}

struct PlyElement {
    name: String,
    count: u64,
    properties: Vec<PlyProperty>,
}

struct PlyProperty {
    name: String,
    /// The type of the length before the items, when this is a list.
    list: Option<Scalar>,
    kind: Scalar,
}

impl PlyElement {
    /// Bytes in a record, or the fewest it can have when it holds lists.
    fn size(&self) -> usize {
        let sizes = self.properties.iter();
        sizes.map(|p| p.list.unwrap_or(p.kind).size()).sum()
    }

    fn has_lists(&self) -> bool {
        self.properties.iter().any(|p| p.list.is_some())
    }

    /// Where in a record the first of `names` is, for a record without lists
    /// before it.
    fn offset(&self, names: &[&str]) -> Option<PlyField> {
        let mut at = 0;
        for property in &self.properties {
            if property.list.is_some() {
                return None;
            }
            if names.contains(&property.name.as_str()) {
                return Some((at, property.kind));
            }
            at += property.kind.size();
        }
        None
    }
}

const PLY_RED: [&str; 3] = ["red", "diffuse_red", "r"];
const PLY_GREEN: [&str; 3] = ["green", "diffuse_green", "g"];
const PLY_BLUE: [&str; 3] = ["blue", "diffuse_blue", "b"];
/// Alpha is left out: tools write zeros there for surfaces they show as solid.
const PLY_COLOUR: [&[&str]; 3] = [&PLY_RED, &PLY_GREEN, &PLY_BLUE];

fn ply_scalar(name: &str) -> Option<Scalar> {
    Some(match name {
        "char" | "int8" => Scalar::I8,
        "uchar" | "uint8" => Scalar::U8,
        "short" | "int16" => Scalar::I16,
        "ushort" | "uint16" => Scalar::U16,
        "int" | "int32" => Scalar::I32,
        "uint" | "uint32" => Scalar::U32,
        "float" | "float32" => Scalar::F32,
        "double" | "float64" => Scalar::F64,
        _ => return None,
    })
}

fn is_ply_indices(property: &PlyProperty) -> bool {
    property.list.is_some() && matches!(&*property.name, "vertex_indices" | "vertex_index")
}

fn probe_ply(src: &mut Source) -> Result<Ply, String> {
    const MAX_HEADER: usize = 64 * 1024;
    let raw = src.read_up_to(0, MAX_HEADER);
    // A bare carriage return may be followed by data that starts with a line
    // feed, so the first line settles how every line ends.
    let ending: &[u8] = match raw.get(3..5) {
        Some(b"\r\n") => b"\r\n",
        Some([b'\r', _]) => b"\r",
        _ => b"\n",
    };
    let mut big = None;
    let mut elements: Vec<PlyElement> = Vec::new();
    let mut at = 3 + ending.len();
    loop {
        let rest = raw.get(at..).unwrap_or_default();
        let Some(end) = rest.windows(ending.len()).position(|w| w == ending) else {
            return Err(DAMAGED.into());
        };
        let line = String::from_utf8_lossy(rest.get(..end).unwrap_or_default());
        at += end + ending.len();
        let words: Vec<&str> = line.split_ascii_whitespace().collect();
        match words[..] {
            ["format", "binary_little_endian", _] => big = Some(false),
            ["format", "binary_big_endian", _] => big = Some(true),
            ["format", "ascii", _] => {
                return Err("This model is stored as text, which cannot be previewed.".into())
            }
            ["element", name, count] => {
                if elements.iter().any(|e| e.name == name) {
                    return Err(DAMAGED.into());
                }
                elements.push(PlyElement {
                    name: name.to_string(),
                    count: count.parse().map_err(|_| DAMAGED)?,
                    properties: Vec::new(),
                });
            }
            ["property", "list", length, kind, name] => {
                let length = ply_scalar(length).filter(|k| k.is_integer());
                elements
                    .last_mut()
                    .ok_or(DAMAGED)?
                    .properties
                    .push(PlyProperty {
                        name: name.to_string(),
                        list: Some(length.ok_or(DAMAGED)?),
                        kind: ply_scalar(kind).ok_or(DAMAGED)?,
                    });
            }
            ["property", kind, name] => {
                elements
                    .last_mut()
                    .ok_or(DAMAGED)?
                    .properties
                    .push(PlyProperty {
                        name: name.to_string(),
                        list: None,
                        kind: ply_scalar(kind).ok_or(DAMAGED)?,
                    });
            }
            ["end_header"] => break,
            [] | ["comment" | "obj_info", ..] => {}
            _ => return Err(DAMAGED.into()),
        }
    }
    let of = |name: &str| elements.iter().find(|e| e.name == name);
    let vertex = of("vertex").ok_or(NO_SURFACES)?;
    let face = of("face").filter(|e| e.count > 0);
    let face = face.ok_or(match of("tristrips") {
        Some(_) => "The way this model stores its surfaces is not supported.",
        None => "This model is points without surfaces, which cannot be previewed.",
    })?;
    let has = |names: &[&str]| vertex.offset(names).is_some();
    if vertex.has_lists() || !(has(&["x"]) && has(&["y"]) && has(&["z"])) {
        return Err("The way this model stores its points is not supported.".into());
    }
    let mut indices = face.properties.iter().filter(|p| is_ply_indices(p));
    if !indices.next().is_some_and(|p| p.kind.is_integer()) || indices.next().is_some() {
        return Err("The way this model stores its surfaces is not supported.".into());
    }
    check_triangles(face.count)?;
    let mut end = at as u64;
    for element in &elements {
        // Records with lists can only be passed one by one.
        if element.has_lists() && element.count > MAX_TRIANGLES {
            return Err(TOO_LARGE.into());
        }
        end = check_span(end, element.count, element.size() as u64, src.len())? as u64
            + element.count * element.size() as u64;
    }
    Ok(Ply {
        big: big.ok_or(DAMAGED)?,
        elements,
        at,
    })
}

/// Reads one record from `at`, handing over each property with its place and
/// its number of items, and answers where the next record starts.
fn ply_record(
    bytes: &[u8],
    big: bool,
    element: &PlyElement,
    mut at: usize,
    mut each: impl FnMut(&PlyProperty, usize, usize),
) -> Option<usize> {
    for property in &element.properties {
        let mut items = 1;
        if let Some(length) = property.list {
            let stated = length.read(bytes, at, big)?;
            if stated < 0.0 {
                return None;
            }
            items = stated as usize;
            at = at.checked_add(length.size())?;
        }
        let end = nth(at, items, property.kind.size())?;
        if end > bytes.len() {
            return None;
        }
        each(property, at, items);
        at = end;
    }
    Some(at)
}

/// Integers above a byte count to their own top; the rest of the integers hold
/// 0 to 255, and fractions 0 to 1.
fn ply_colour(kind: Scalar, value: f64) -> u8 {
    let scaled = match kind {
        Scalar::U16 => value / 257.0,
        Scalar::F32 | Scalar::F64 => value * 255.0,
        _ => value,
    };
    // The cast sends everything outside 0 to 255 to the nearer end.
    scaled.round() as u8
}

/// Where in a record a value is, and its type.
type PlyField = (usize, Scalar);

/// Reads the records of the vertex element.
struct PlyVertices<'a> {
    bytes: &'a [u8],
    big: bool,
    at: usize,
    count: usize,
    size: usize,
    position: [PlyField; 3],
    normal: Option<[PlyField; 3]>,
    colour: Option<[PlyField; 3]>,
}

impl PlyVertices<'_> {
    fn read(&self, record: usize, (at, kind): PlyField) -> f64 {
        // The probe found every record inside the file.
        kind.read(self.bytes, record.saturating_add(at), self.big)
            .unwrap_or(f64::NAN)
    }

    fn vertex(&self, index: usize) -> Option<([f32; 3], [f64; 3], [u8; 4])> {
        if index >= self.count {
            return None;
        }
        let record = nth(self.at, index, self.size)?;
        let position = self.position.map(|field| self.read(record, field) as f32);
        let normal = match self.normal {
            Some(fields) => fields.map(|field| self.read(record, field)),
            None => [0.0; 3],
        };
        Some((position, normal, self.colour(record)))
    }

    fn colour(&self, record: usize) -> [u8; 4] {
        let mut colour = WHITE;
        for (slot, &field) in colour.iter_mut().zip(self.colour.iter().flatten()) {
            *slot = ply_colour(field.1, self.read(record, field));
        }
        colour
    }

    /// Some tools fill in one colour for the points when only the faces have
    /// any.
    fn is_plain(&self) -> bool {
        let first = self.colour(self.at);
        let records = (1..self.count).filter_map(|index| nth(self.at, index, self.size));
        self.colour.is_none() || records.into_iter().all(|at| self.colour(at) == first)
    }
}

fn decode_ply(bytes: &[u8], ply: &Ply) -> Result<Mesh, String> {
    let (mut vertices, mut faces) = (None, None);
    let mut at = ply.at;
    for element in &ply.elements {
        match element.name.as_str() {
            "vertex" => vertices = Some((element, at)),
            "face" => faces = Some((element, at)),
            _ => {}
        }
        if vertices.is_some() && faces.is_some() {
            break;
        }
        let count = usize::try_from(element.count).map_err(|_| ENDS_EARLY)?;
        if element.has_lists() {
            for _ in 0..count {
                at = ply_record(bytes, ply.big, element, at, |_, _, _| {}).ok_or(ENDS_EARLY)?;
            }
        } else {
            at = nth(at, count, element.size()).ok_or(ENDS_EARLY)?;
        }
    }
    let ((element, start), (face, mut at)) = vertices.zip(faces).ok_or(DAMAGED)?;
    check_span(
        start as u64,
        element.count,
        element.size() as u64,
        bytes.len() as u64,
    )?;
    let three = |names: [&[&str]; 3]| {
        let [a, b, c] = names.map(|names| element.offset(names));
        Some([a?, b?, c?])
    };
    let vertices = PlyVertices {
        bytes,
        big: ply.big,
        at: start,
        count: usize::try_from(element.count).map_err(|_| ENDS_EARLY)?,
        size: element.size(),
        position: three([&["x"], &["y"], &["z"]]).ok_or(DAMAGED)?,
        normal: three([&["nx"], &["ny"], &["nz"]]),
        colour: three(PLY_COLOUR),
    };
    let plain = vertices.is_plain();
    let mut mesh = Mesh::new(usize::try_from(face.count).map_err(|_| TOO_LARGE)?, false);
    let mut triangles = 0u64;
    for _ in 0..face.count {
        let (mut indices, mut colour) = ((at, 0, Scalar::U8), [None; 3]);
        at = ply_record(bytes, ply.big, face, at, |property, at, items| {
            if is_ply_indices(property) {
                indices = (at, items, property.kind);
            } else if property.list.is_none() {
                let names = PLY_COLOUR.iter().zip(&mut colour);
                for (_, slot) in names.filter(|(n, _)| n.contains(&&*property.name)) {
                    let value = property.kind.read(bytes, at, ply.big);
                    *slot = value.map(|value| ply_colour(property.kind, value));
                }
            }
        })
        .ok_or(ENDS_EARLY)?;
        let (first, corners, kind) = indices;
        triangles = triangles.saturating_add(corners.saturating_sub(2) as u64);
        if triangles > MAX_TRIANGLES {
            return Err(TOO_LARGE.into());
        }
        let whole_face = match colour {
            [Some(r), Some(g), Some(b)] if plain => Some([r, g, b, 255]),
            _ => None,
        };
        let corner = |nth_corner: usize| {
            let index = nth(first, nth_corner, kind.size())
                .and_then(|at| kind.read(bytes, at, ply.big))
                .filter(|&index| index >= 0.0)?;
            let (position, normal, colour) = vertices.vertex(index as usize)?;
            Some((position, normal, whole_face.unwrap_or(colour)))
        };
        if corners < 3 {
            continue;
        }
        let a = corner(0).ok_or(DAMAGED)?;
        let mut b = corner(1).ok_or(DAMAGED)?;
        for next in 2..corners {
            let c = corner(next).ok_or(DAMAGED)?;
            mesh.push([a.0, b.0, c.0], Some([a.1, b.1, c.1]), [a.2, b.2, c.2]);
            b = c;
        }
    }
    Ok(mesh)
}

// ---- Quake II ----

struct Md2 {
    vertices: usize,
    triangles: usize,
    triangles_at: usize,
    frame_at: usize,
}

fn probe_md2(src: &Source, head: &[u8]) -> Result<Md2, String> {
    let get = |at| field::u32le(head, at).ok_or(ENDS_EARLY);
    if get(4)? != 8 {
        return Err("This version of Quake II model is not supported.".into());
    }
    let (vertices, triangles, frames) = (get(24)?, get(32)?, get(40)?);
    check_triangles(u64::from(triangles))?;
    // Triangles count vertices in sixteen bits.
    if frames == 0 || !(1..=65_536).contains(&vertices) {
        return Err(DAMAGED.into());
    }
    let triangles_at = check_span(get(52)?.into(), triangles.into(), 12, src.len())?;
    let frame_at = check_span(get(56)?.into(), u64::from(vertices) + 10, 4, src.len())?;
    Ok(Md2 {
        vertices: vertices as usize,
        triangles: triangles as usize,
        triangles_at,
        frame_at,
    })
}

/// A vertex has one normal for all its triangles, stored as a number in a list
/// that is part of the game and not of the file. The average over those
/// triangles is the same thing before it was rounded to that list.
fn decode_md2(bytes: &[u8], md2: &Md2) -> Result<Mesh, String> {
    let scale = vec3le(bytes, md2.frame_at).ok_or(ENDS_EARLY)?;
    let origin = vec3le(bytes, md2.frame_at.saturating_add(12)).ok_or(ENDS_EARLY)?;
    let raw = nth(md2.frame_at, md2.vertices, 4)
        .and_then(|end| bytes.get(md2.frame_at.checked_add(40)?..end.checked_add(40)?))
        .ok_or(ENDS_EARLY)?;
    let points: Vec<[f32; 3]> = (raw.as_chunks::<4>().0.iter())
        .map(|v| [0, 1, 2].map(|axis| f32::from(v[axis]) * scale[axis] + origin[axis]))
        .collect();
    let raw = nth(md2.triangles_at, md2.triangles, 12)
        .and_then(|end| bytes.get(md2.triangles_at..end))
        .ok_or(ENDS_EARLY)?;
    // Quake winds its triangles clockwise.
    let corners = |raw: &[u8; 12]| [4, 2, 0].map(|at| u16::from_le_bytes([raw[at], raw[at + 1]]));
    let mut normals = vec![[0.0f64; 3]; points.len()];
    for triangle in raw.as_chunks::<12>().0 {
        let corners = corners(triangle).map(usize::from);
        let p = corners.map(|i| points.get(i).copied());
        let [Some(a), Some(b), Some(c)] = p else {
            return Err(DAMAGED.into());
        };
        let area = facing(&[a, b, c]);
        for index in corners {
            if let Some(normal) = normals.get_mut(index) {
                *normal = [0, 1, 2].map(|axis| normal[axis] + area[axis]);
            }
        }
    }
    let mut mesh = Mesh::new(md2.triangles, true);
    for triangle in raw.as_chunks::<12>().0 {
        let corners = corners(triangle).map(usize::from);
        // The first pass checked every index.
        let p = corners.map(|i| points.get(i).copied().unwrap_or([f32::NAN; 3]));
        let n = corners.map(|i| normals.get(i).copied().unwrap_or_default());
        mesh.push(p, Some(n), [WHITE; 3]);
    }
    Ok(mesh)
}

// ---- Quake III ----

struct Md3Surface {
    vertices: usize,
    triangles: usize,
    vertices_at: usize,
    triangles_at: usize,
}

fn probe_md3(src: &mut Source, head: &[u8]) -> Result<Vec<Md3Surface>, String> {
    const MAX_SURFACES: u32 = 4096;
    let get = |at| field::u32le(head, at).ok_or(ENDS_EARLY);
    if get(4)? != 15 {
        return Err("This version of Quake III model is not supported.".into());
    }
    let (frames, count) = (get(76)?, get(84)?);
    if frames == 0 {
        return Err(DAMAGED.into());
    }
    if count > MAX_SURFACES {
        return Err(TOO_MANY_PARTS.into());
    }
    let mut at = u64::from(get(100)?);
    let mut total = 0u64;
    let mut surfaces = Vec::new();
    for _ in 0..count {
        let raw = src.read_at(at, 108).ok_or(ENDS_EARLY)?;
        let get = |at| field::u32le(&raw, at).map(u64::from).ok_or(ENDS_EARLY);
        let (vertices, triangles, size) = (get(80)?, get(84)?, get(104)?);
        // A surface cannot end inside its own header, so the walk moves on.
        if !raw.starts_with(b"IDP3") || size < 108 {
            return Err(DAMAGED.into());
        }
        total += triangles;
        if total > MAX_TRIANGLES {
            return Err(TOO_LARGE.into());
        }
        let vertices_at = check_span(at + get(100)?, vertices, 8, src.len())?;
        let triangles_at = check_span(at + get(88)?, triangles, 12, src.len())?;
        surfaces.push(Md3Surface {
            vertices: usize::try_from(vertices).map_err(|_| ENDS_EARLY)?,
            triangles: usize::try_from(triangles).map_err(|_| ENDS_EARLY)?,
            vertices_at,
            triangles_at,
        });
        at += size;
    }
    check_triangles(total)?;
    Ok(surfaces)
}

fn decode_md3(bytes: &[u8], surfaces: &[Md3Surface]) -> Result<Mesh, String> {
    // Two angles of a byte each.
    let turn: Vec<(f64, f64)> = (0..256)
        .map(|step| (f64::from(step) * std::f64::consts::TAU / 256.0).sin_cos())
        .collect();
    let mut mesh = Mesh::new(surfaces.iter().map(|s| s.triangles).sum(), true);
    for surface in surfaces {
        let vertex = |index: u32| {
            let index = usize::try_from(index).ok()?;
            if index >= surface.vertices {
                return None;
            }
            let at = nth(surface.vertices_at, index, 8)?;
            let raw: &[u8; 8] = bytes.get(at..at.checked_add(8)?)?.try_into().ok()?;
            let axis = |at: usize| f32::from(i16::from_le_bytes([raw[at], raw[at + 1]])) / 64.0;
            let (sin_tilt, cos_tilt) = *turn.get(usize::from(raw[6]))?;
            let (sin_turn, cos_turn) = *turn.get(usize::from(raw[7]))?;
            Some((
                [axis(0), axis(2), axis(4)],
                [cos_turn * sin_tilt, sin_turn * sin_tilt, cos_tilt],
            ))
        };
        for triangle in 0..surface.triangles {
            let at = nth(surface.triangles_at, triangle, 12).ok_or(ENDS_EARLY)?;
            let corner = |at: Option<usize>| {
                let index = field::u32le(bytes, at?)?;
                vertex(index)
            };
            // Quake winds its triangles clockwise.
            let a = corner(at.checked_add(8)).ok_or(DAMAGED)?;
            let b = corner(at.checked_add(4)).ok_or(DAMAGED)?;
            let c = corner(Some(at)).ok_or(DAMAGED)?;
            mesh.push([a.0, b.0, c.0], Some([a.1, b.1, c.1]), [WHITE; 3]);
        }
    }
    Ok(mesh)
}

// ---- 3D Studio ----

struct Studio {
    objects: Vec<StudioObject>,
    /// The bodies of the material chunks, as offset and length.
    materials: Vec<(usize, usize)>,
}

#[derive(Default)]
struct StudioObject {
    points: usize,
    points_at: usize,
    faces: usize,
    /// The body of the face chunk after its count, as offset and length.
    faces_body: (usize, usize),
}

/// The magic is two bytes, so the first chunk must also span the file and hold
/// a chunk that belongs there.
fn is_studio(src: &Source, head: &[u8]) -> bool {
    head.starts_with(&[0x4D, 0x4D])
        && field::u32le(head, 2).map(u64::from) == Some(src.len())
        && matches!(field::u16le(head, 6), Some(0x0002 | 0x3D3D | 0x3D3E))
}

/// Walks the chunks of one level in the file.
struct StudioWalk<'a, 'b> {
    src: &'a mut Source<'b>,
    left: u32,
}

impl StudioWalk<'_, '_> {
    /// The chunk at `*at`, as its kind and where its body starts and ends.
    fn next(&mut self, at: &mut u64, end: u64) -> Result<Option<(u16, u64, u64)>, String> {
        if *at >= end {
            return Ok(None);
        }
        self.left = self.left.checked_sub(1).ok_or(TOO_MANY_PARTS)?;
        let start = *at;
        // The size was checked against the file, so only the budget can fail.
        let raw = self.src.read_up_to(start, 6);
        let (Some(id), Some(len)) = (field::u16le(&raw, 0), field::u32le(&raw, 2)) else {
            return Err(if start + 6 > self.src.len() {
                DAMAGED.into()
            } else {
                TOO_MANY_PARTS.into()
            });
        };
        let next = start + u64::from(len);
        if len < 6 || next > end {
            return Err(DAMAGED.into());
        }
        *at = next;
        Ok(Some((id, start + 6, next)))
    }

    fn count(&mut self, body: u64) -> Result<u16, String> {
        let raw = self.src.read_at(body, 2);
        Ok(raw.and_then(|raw| field::u16le(&raw, 0)).ok_or(DAMAGED)?)
    }
}

fn probe_studio(src: &mut Source) -> Result<Studio, String> {
    const MAX_CHUNKS: u32 = 16_000;
    let len = src.len();
    let mut walk = StudioWalk {
        src,
        left: MAX_CHUNKS,
    };
    let mut found = Studio {
        objects: Vec::new(),
        materials: Vec::new(),
    };
    let mut total = 0u64;
    let mut at = 6;
    while let Some((id, body, end)) = walk.next(&mut at, len)? {
        if id != 0x3D3D {
            continue;
        }
        let mut at = body;
        while let Some((id, body, end)) = walk.next(&mut at, end)? {
            match id {
                0xAFFF => found.materials.push(studio_range(body, end)?),
                0x4000 => {
                    let object = studio_object(&mut walk, body, end)?;
                    total += object.faces as u64;
                    if total > MAX_TRIANGLES {
                        return Err(TOO_LARGE.into());
                    }
                    if object.faces > 0 {
                        found.objects.push(object);
                    }
                }
                _ => {}
            }
        }
    }
    check_triangles(total)?;
    Ok(found)
}

fn studio_range(at: u64, end: u64) -> Result<(usize, usize), String> {
    let at = usize::try_from(at).map_err(|_| ENDS_EARLY)?;
    let end = usize::try_from(end).map_err(|_| ENDS_EARLY)?;
    Ok((at, end.checked_sub(at).ok_or(DAMAGED)?))
}

/// Points are stored where they stand in the scene; the matrix beside them only
/// records how they got there.
fn studio_object(walk: &mut StudioWalk, body: u64, end: u64) -> Result<StudioObject, String> {
    const MAX_NAME: usize = 256;
    let name = walk.src.read_up_to(body, MAX_NAME);
    let name = name.iter().position(|&b| b == 0).ok_or(DAMAGED)?;
    let mut object = StudioObject::default();
    let mut at = body + name as u64 + 1;
    while let Some((id, body, end)) = walk.next(&mut at, end)? {
        if id != 0x4100 {
            continue;
        }
        let mut at = body;
        while let Some((id, body, end)) = walk.next(&mut at, end)? {
            match id {
                0x4110 => {
                    let count = walk.count(body)?;
                    object.points_at = check_span(body + 2, count.into(), 12, end)?;
                    object.points = count.into();
                }
                0x4120 => {
                    let count = walk.count(body)?;
                    check_span(body + 2, count.into(), 8, end)?;
                    object.faces_body = studio_range(body + 2, end)?;
                    object.faces = count.into();
                }
                _ => {}
            }
        }
    }
    Ok(object)
}

/// The chunks of one level, from memory. Ends at the first that does not fit.
fn studio_chunks(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let len = usize::try_from(field::u32le(rest, 2)?).ok()?;
        let found = (field::u16le(rest, 0)?, rest.get(6..len)?);
        rest = rest.get(len..)?;
        Some(found)
    })
}

/// The name and the diffuse colour, with transparency as alpha. A picture on
/// the surface takes the place of the colour, so then it is white.
fn studio_material(data: &[u8]) -> Option<(&[u8], [u8; 4])> {
    let (mut name, mut colour, mut textured) = (None, WHITE, false);
    for (id, body) in studio_chunks(data) {
        match id {
            0xA000 => name = body.split(|&b| b == 0).next(),
            0xA020 => {
                // Later kinds repeat the colour for another gamma.
                let rgb = studio_chunks(body).find_map(|(id, body)| match id {
                    0x0011 | 0x0012 => body.first_chunk::<3>().copied(),
                    0x0010 | 0x0013 => {
                        Some(vec3le(body, 0)?.map(|c| ply_colour(Scalar::F32, f64::from(c))))
                    }
                    _ => None,
                });
                if let Some(rgb) = rgb {
                    colour[..3].copy_from_slice(&rgb);
                }
            }
            0xA200 => textured = true,
            0xA050 => {
                let percent = studio_chunks(body).find_map(|(id, body)| match id {
                    0x0030 => field::u16le(body, 0).map(f64::from),
                    0x0031 => f32le(body, 0).map(|part| f64::from(part) * 100.0),
                    _ => None,
                });
                let percent = percent.filter(|p| (0.0..=100.0).contains(p)).unwrap_or(0.0);
                colour[3] = (255.0 - percent * 2.55).round() as u8;
            }
            _ => {}
        }
    }
    if textured {
        colour[..3].fill(255);
    }
    Some((name?, colour))
}

fn decode_studio(bytes: &[u8], studio: &Studio) -> Result<Mesh, String> {
    let slice = |(at, len): (usize, usize)| bytes.get(at..at.checked_add(len)?);
    let materials: HashMap<&[u8], [u8; 4]> = (studio.materials.iter())
        .filter_map(|&range| studio_material(slice(range)?))
        .collect();
    let mut mesh = Mesh::new(studio.objects.iter().map(|o| o.faces).sum(), true);
    for object in &studio.objects {
        let body = slice(object.faces_body).ok_or(ENDS_EARLY)?;
        let (faces, extra) = object
            .faces
            .checked_mul(8)
            .and_then(|end| body.split_at_checked(end))
            .ok_or(ENDS_EARLY)?;
        let mut colours = vec![WHITE; object.faces];
        for (_, body) in studio_chunks(extra).filter(|&(id, _)| id == 0x4130) {
            let end = body.iter().position(|&b| b == 0).ok_or(DAMAGED)?;
            let (name, list) = body.split_at_checked(end).ok_or(DAMAGED)?;
            let Some(&colour) = materials.get(name) else {
                continue;
            };
            let count = field::u16le(list, 1).ok_or(DAMAGED)?;
            let list = list.get(3..).unwrap_or_default().as_chunks::<2>().0;
            for &index in list.iter().take(count.into()) {
                let face = colours.get_mut(usize::from(u16::from_le_bytes(index)));
                *face.ok_or(DAMAGED)? = colour;
            }
        }
        for (face, colour) in faces.as_chunks::<8>().0.iter().zip(colours) {
            let corner = |at: usize| {
                let index = usize::from(u16::from_le_bytes([face[at], face[at + 1]]));
                let at = nth(object.points_at, index, 12)?;
                (index < object.points).then(|| vec3le(bytes, at))?
            };
            let [Some(a), Some(b), Some(c)] = [0, 2, 4].map(corner) else {
                return Err(DAMAGED.into());
            };
            mesh.push([a, b, c], None, [colour; 3]);
        }
    }
    Ok(mesh)
}

// ---- JSON ----

/// A parsed document, borrowing its text. Members are sorted by name, so that
/// looking one up in a huge object is cheap however often it is done.
enum Json<'a> {
    Null,
    Bool(bool),
    Number(f64),
    Text(Cow<'a, str>),
    List(Vec<Json<'a>>),
    Object(Vec<(Cow<'a, str>, Json<'a>)>),
}

struct JsonReader<'a> {
    text: &'a str,
    at: usize,
    /// Values still allowed, which bounds the memory of the tree.
    left: u32,
}

impl<'a> JsonReader<'a> {
    fn peek(&mut self) -> Option<u8> {
        let rest = self.text.as_bytes().get(self.at..)?;
        let blank = |b: &u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n');
        self.at += rest.iter().take_while(|b| blank(b)).count();
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.at += 1)
    }

    fn word(&mut self, word: &str, value: Json<'a>) -> Option<Json<'a>> {
        let rest = self.text.get(self.at..)?;
        rest.starts_with(word).then(|| {
            self.at += word.len();
            value
        })
    }

    /// `None` for anything that is not JSON, nests deeper than `depth`, or
    /// holds more values than allowed.
    fn value(&mut self, depth: u32) -> Option<Json<'a>> {
        self.left = self.left.checked_sub(1)?;
        match self.peek()? {
            b'{' => {
                let depth = depth.checked_sub(1)?;
                self.at += 1;
                let mut members = Vec::new();
                if self.peek()? == b'}' {
                    self.at += 1;
                    return Some(Json::Object(members));
                }
                loop {
                    let name = self.string()?;
                    self.eat(b':')?;
                    members.push((name, self.value(depth)?));
                    match self.peek()? {
                        b',' => self.at += 1,
                        b'}' => break,
                        _ => return None,
                    }
                }
                self.at += 1;
                // Stable, so the last of two equal names stays the last.
                members.sort_by(|a, b| a.0.cmp(&b.0));
                Some(Json::Object(members))
            }
            b'[' => {
                let depth = depth.checked_sub(1)?;
                self.at += 1;
                let mut items = Vec::new();
                if self.peek()? == b']' {
                    self.at += 1;
                    return Some(Json::List(items));
                }
                loop {
                    items.push(self.value(depth)?);
                    match self.peek()? {
                        b',' => self.at += 1,
                        b']' => break,
                        _ => return None,
                    }
                }
                self.at += 1;
                Some(Json::List(items))
            }
            b'"' => self.string().map(Json::Text),
            b'n' => self.word("null", Json::Null),
            b't' => self.word("true", Json::Bool(true)),
            b'f' => self.word("false", Json::Bool(false)),
            b'-' | b'0'..=b'9' => {
                let rest = self.text.get(self.at..)?;
                let part = |b: u8| matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E');
                let end = rest.bytes().position(|b| !part(b)).unwrap_or(rest.len());
                self.at += end;
                rest.get(..end)?.parse().ok().map(Json::Number)
            }
            _ => None,
        }
    }

    fn string(&mut self) -> Option<Cow<'a, str>> {
        self.eat(b'"')?;
        let mut decoded: Option<String> = None;
        loop {
            let rest = self.text.get(self.at..)?;
            let end = rest.find(['"', '\\'])?;
            let plain = rest.get(..end)?;
            let quoted = rest.as_bytes().get(end) == Some(&b'"');
            self.at += end + 1;
            if quoted {
                return Some(match decoded {
                    None => Cow::Borrowed(plain),
                    Some(text) => Cow::Owned(text + plain),
                });
            }
            let text = decoded.get_or_insert_with(String::new);
            text.push_str(plain);
            let escape = *self.text.as_bytes().get(self.at)?;
            self.at += 1;
            text.push(match escape {
                b'"' | b'\\' | b'/' => char::from(escape),
                b'b' => '\u{8}',
                b'f' => '\u{C}',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'u' => self.code_point()?,
                _ => return None,
            });
        }
    }

    fn code_unit(&mut self) -> Option<u16> {
        let digits = self.text.get(self.at..self.at + 4)?;
        self.at += 4;
        let hex = digits.bytes().all(|b| b.is_ascii_hexdigit());
        hex.then(|| u16::from_str_radix(digits, 16).ok())?
    }

    fn code_point(&mut self) -> Option<char> {
        let first = self.code_unit()?;
        if !(0xD800..0xDC00).contains(&first) {
            return char::from_u32(first.into());
        }
        let rest = self.text.get(self.at..)?;
        self.at += rest.starts_with("\\u").then_some(2)?;
        let pair = [first, self.code_unit()?];
        char::decode_utf16(pair).next()?.ok()
    }
}

fn parse_json(raw: &[u8]) -> Option<Json<'_>> {
    const MAX_VALUES: u32 = 1_000_000;
    const MAX_DEPTH: u32 = 64;
    // Some exporters pad with zero bytes instead of spaces.
    let end = raw.iter().rposition(|&b| b != 0)? + 1;
    let mut reader = JsonReader {
        text: std::str::from_utf8(raw.get(..end)?).ok()?,
        at: 0,
        left: MAX_VALUES,
    };
    let value = reader.value(MAX_DEPTH)?;
    reader.peek().is_none().then_some(value)
}

impl<'a> Json<'a> {
    fn get(&self, name: &str) -> Option<&Json<'a>> {
        let Self::Object(members) = self else {
            return None;
        };
        let end = members.partition_point(|(key, _)| key.as_ref() <= name);
        let (key, value) = members.get(end.checked_sub(1)?)?;
        (key == name && !matches!(value, Self::Null)).then_some(value)
    }

    fn path(&self, names: &[&str]) -> Option<&Json<'a>> {
        names.iter().try_fold(self, |value, name| value.get(name))
    }

    /// The items of a list; none when it is missing.
    fn list(&self, name: &str) -> &[Json<'a>] {
        match self.get(name) {
            Some(Self::List(items)) => items,
            _ => &[],
        }
    }

    fn text(&self, name: &str) -> Option<&str> {
        match self.get(name)? {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    fn number(&self) -> Option<f64> {
        match self {
            Self::Number(value) if value.is_finite() => Some(*value),
            _ => None,
        }
    }

    fn whole(&self) -> Option<usize> {
        let value = self.number()?;
        let whole = value.fract() == 0.0 && (0.0..=9.0e15).contains(&value);
        whole.then_some(value as usize)
    }

    /// `None` when missing; an error when it is there and not a count.
    fn index(&self, name: &str) -> Result<Option<usize>, String> {
        let value = self.get(name);
        Ok(value.map(|v| v.whole().ok_or(DAMAGED)).transpose()?)
    }

    fn numbers<const N: usize>(&self, name: &str) -> Result<Option<[f64; N]>, String> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let Self::List(items) = value else {
            return Err(DAMAGED.into());
        };
        let numbers: Option<Vec<f64>> = items.iter().take(N + 1).map(Json::number).collect();
        let numbers = numbers.and_then(|n| <[f64; N]>::try_from(n).ok());
        Ok(Some(numbers.ok_or(DAMAGED)?))
    }
}

// ---- GLB ----

struct Glb {
    draws: Vec<Draw>,
    skins: BTreeMap<usize, Skin>,
    triangles: usize,
}

/// One primitive where one node puts it.
struct Draw {
    mode: Mode,
    /// Corners in drawing order, before `mode` turns them into triangles.
    corners: usize,
    indices: Option<Accessor>,
    position: Accessor,
    normal: Option<Accessor>,
    colour: Option<Accessor>,
    /// Shape changes that are on: weight, position offsets, normal offsets.
    shapes: Vec<(f64, Option<Accessor>, Option<Accessor>)>,
    /// The skin, and the sets of joints and weights.
    skin: Option<(usize, Vec<(Accessor, Accessor)>)>,
    place: Matrix,
    /// Linear, as the file has it.
    base: [f64; 4],
    /// Alpha means transparency.
    blend: bool,
}

struct Skin {
    /// Where each joint is.
    joints: Vec<Matrix>,
    /// What takes a vertex to its joint; nothing when it already is there.
    inverse: Option<Accessor>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Triangles,
    Strip,
    Fan,
}

impl Mode {
    fn triangles(self, corners: usize) -> usize {
        match self {
            Self::Triangles => corners / 3,
            Self::Strip | Self::Fan => corners.saturating_sub(2),
        }
    }

    fn corners(self, triangle: usize) -> [usize; 3] {
        match self {
            Self::Triangles => [triangle * 3, triangle * 3 + 1, triangle * 3 + 2],
            // Every second triangle of a strip is wound the other way.
            Self::Strip => [
                triangle,
                triangle + 1 + triangle % 2,
                triangle + 2 - triangle % 2,
            ],
            Self::Fan => [0, triangle + 1, triangle + 2],
        }
    }
}

/// Rows of an affine transform; the fourth, `0 0 0 1`, is left out.
type Matrix = [[f64; 4]; 3];

const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// `a` after `b`.
fn compose(a: &Matrix, b: &Matrix) -> Matrix {
    a.map(|row| {
        [0, 1, 2, 3].map(|c| {
            let moved = if c == 3 { row[3] } else { 0.0 };
            row[0] * b[0][c] + row[1] * b[1][c] + row[2] * b[2][c] + moved
        })
    })
}

fn transform(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2] + row[3])
}

/// Turns a normal so that it stays square to its surface under any scale, and
/// says whether the transform mirrors.
fn turn_normal(m: &Matrix, n: [f64; 3]) -> ([f64; 3], bool) {
    let row = |r: usize| [m[r][0], m[r][1], m[r][2]];
    let sides = [
        cross(row(1), row(2)),
        cross(row(2), row(0)),
        cross(row(0), row(1)),
    ];
    let mirrored = dot(row(0), sides[0]) < 0.0;
    let sign = if mirrored { -1.0 } else { 1.0 };
    (sides.map(|side| sign * dot(side, n)), mirrored)
}

/// Column by column, as glTF stores it.
fn affine(m: [f64; 16]) -> Result<Matrix, String> {
    let last = [m[3], m[7], m[11], m[15] - 1.0];
    if last.iter().any(|c| c.abs() > 1.0e-4) {
        return Err(DAMAGED.into());
    }
    Ok([0, 1, 2].map(|r| [m[r], m[r + 4], m[r + 8], m[r + 12]]))
}

fn node_matrix(node: &Json) -> Result<Matrix, String> {
    if let Some(matrix) = node.numbers::<16>("matrix")? {
        return affine(matrix);
    }
    let moved = node.numbers::<3>("translation")?.unwrap_or_default();
    let scale = node.numbers::<3>("scale")?.unwrap_or([1.0; 3]);
    let turn = node.numbers::<4>("rotation")?;
    let [x, y, z, w] = turn.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let length = x * x + y * y + z * z + w * w;
    let s = if length > 0.0 { 2.0 / length } else { 0.0 };
    let turn = [
        [
            1.0 - s * (y * y + z * z),
            s * (x * y - z * w),
            s * (x * z + y * w),
        ],
        [
            s * (x * y + z * w),
            1.0 - s * (x * x + z * z),
            s * (y * z - x * w),
        ],
        [
            s * (x * z - y * w),
            s * (y * z + x * w),
            1.0 - s * (x * x + y * y),
        ],
    ];
    Ok([0, 1, 2].map(|r| {
        let row = turn[r];
        [
            row[0] * scale[0],
            row[1] * scale[1],
            row[2] * scale[2],
            moved[r],
        ]
    }))
}

/// Where the values of an accessor are. All of them are inside the file.
#[derive(Clone)]
struct Accessor {
    id: usize,
    /// The first value; without it every value is zero.
    at: Option<usize>,
    stride: usize,
    kind: Scalar,
    width: usize,
    normalized: bool,
    count: usize,
    sparse: Option<Sparse>,
}

/// Values that replace some of the ones in the main list.
#[derive(Clone)]
struct Sparse {
    count: usize,
    indices_at: usize,
    indices: Scalar,
    values_at: usize,
}

impl Sparse {
    fn index(&self, bytes: &[u8], nth_index: usize) -> Option<usize> {
        let at = nth(self.indices_at, nth_index, self.indices.size())?;
        Some(self.indices.read(bytes, at, false)? as usize)
    }

    fn find(&self, bytes: &[u8], index: usize) -> Option<usize> {
        let (mut low, mut high) = (0, self.count);
        while low < high {
            let middle = low + (high - low) / 2;
            match self.index(bytes, middle)?.cmp(&index) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Equal => return Some(middle),
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        None
    }

    fn is_sorted(&self, bytes: &[u8], count: usize) -> bool {
        let indices = (0..self.count).map(|i| self.index(bytes, i));
        let mut least = 0;
        for index in indices {
            match index {
                Some(index) if index >= least && index < count => least = index + 1,
                _ => return false,
            }
        }
        true
    }
}

impl Accessor {
    /// Proving the sparse list sorted, in triangles. Charged for every use: two
    /// accessors can share a list, so the file's size bounds nothing.
    fn sort_work(&self) -> usize {
        self.sparse.as_ref().map_or(0, |sparse| sparse.count / 16)
    }

    /// The value at `index`, short ones filled up with zeros; `None` past the
    /// end.
    fn read<const N: usize>(&self, bytes: &[u8], index: usize) -> Option<[f64; N]> {
        if index >= self.count {
            return None;
        }
        let mut out = [0.0; N];
        let replaced = (self.sparse.as_ref())
            .and_then(|sparse| Some((sparse.values_at, sparse.find(bytes, index)?)));
        let mut at = match (replaced, self.at) {
            (Some((at, place)), _) => nth(at, place, self.width * self.kind.size())?,
            (None, Some(at)) => nth(at, index, self.stride)?,
            (None, None) => return Some(out),
        };
        for slot in out.iter_mut().take(self.width) {
            let value = self.kind.read(bytes, at, false)?;
            *slot = if self.normalized {
                match self.kind {
                    Scalar::I8 => (value / 127.0).max(-1.0),
                    Scalar::U8 => value / 255.0,
                    Scalar::I16 => (value / 32_767.0).max(-1.0),
                    Scalar::U16 => value / 65_535.0,
                    _ => value,
                }
            } else {
                value
            };
            at += self.kind.size();
        }
        Some(out)
    }
}

/// The document and the binary chunk behind it.
struct Gltf<'a> {
    root: Json<'a>,
    data_at: u64,
    data_len: u64,
    len: u64,
}

const COMPRESSED: &str = "The shape in this model is compressed, which cannot be previewed.";
const ELSEWHERE: &str = "This model keeps its shape in another file, so it cannot be previewed.";

/// The turn a large description waits for. A small one needs none, so no other
/// file waits behind a large model.
fn description_turn(bytes: usize) -> Option<std::sync::MutexGuard<'static, ()>> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    (bytes > LARGE_DESCRIPTION).then(|| ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

fn probe_glb(src: &mut Source, head: &[u8]) -> Result<Glb, String> {
    let get = |at| field::u32le(head, at).ok_or(ENDS_EARLY);
    if get(4)? != 2 {
        return Err("This version of glTF is not supported.".into());
    }
    if u64::from(get(8)?) > src.len() {
        return Err(ENDS_EARLY.into());
    }
    let json_len = get(12)?;
    if head.get(16..20) != Some(b"JSON") {
        return Err(DAMAGED.into());
    }
    if 20 + u64::from(json_len) > src.len() {
        return Err(ENDS_EARLY.into());
    }
    let json_bytes = usize::try_from(json_len).ok();
    // Held until the parsed description is dropped.
    let _turn = json_bytes.and_then(description_turn);
    let raw = json_bytes.and_then(|len| src.read_at(20, len));
    let raw = raw.ok_or("The description in this model is too large to preview.")?;
    let next = 20 + u64::from(json_len);
    let chunk = src.read_up_to(next, 8);
    let data_len = match (field::u32le(&chunk, 0), chunk.get(4..8)) {
        (Some(len), Some(b"BIN\0")) => u64::from(len),
        _ => 0,
    };
    let data_at = if data_len > 0 { next + 8 } else { next };
    if data_at + data_len > src.len() {
        return Err(ENDS_EARLY.into());
    }
    let gltf = Gltf {
        root: parse_json(&raw).ok_or(DAMAGED)?,
        data_at,
        data_len,
        len: src.len(),
    };
    gltf.check_extensions()?;
    gltf.plan()
}

impl Gltf<'_> {
    /// An extension that a reader must know is refused unless leaving it out
    /// changes only how the surface looks, or it is handled here.
    fn check_extensions(&self) -> Result<(), String> {
        const HARMLESS: [&str; 10] = [
            "KHR_materials_",
            "KHR_texture_",
            "EXT_texture_",
            "MSFT_texture_",
            "KHR_lights_",
            "EXT_lights_",
            "KHR_xmp",
            "KHR_animation_pointer",
            "KHR_node_visibility",
            "KHR_mesh_quantization",
        ];
        for name in self.root.list("extensionsRequired") {
            let Json::Text(name) = name else {
                return Err(DAMAGED.into());
            };
            if name.contains("draco") || name.contains("meshopt") {
                return Err(COMPRESSED.into());
            }
            if !HARMLESS.iter().any(|known| name.starts_with(known)) {
                return Err("This model needs a glTF extension that is not supported.".into());
            }
        }
        Ok(())
    }

    fn item(&self, list: &str, index: usize) -> Result<&Json<'_>, String> {
        Ok(self.root.list(list).get(index).ok_or(DAMAGED)?)
    }

    /// `count` values of `size` bytes from `offset` in a buffer view, as the
    /// place of the first and the distance between them.
    fn span(
        &self,
        view: usize,
        offset: usize,
        count: usize,
        size: usize,
    ) -> Result<(usize, usize), String> {
        let view = self.item("bufferViews", view)?;
        let buffer = view.index("buffer")?.ok_or(DAMAGED)?;
        if buffer != 0 || self.item("buffers", 0)?.get("uri").is_some() || self.data_len == 0 {
            let compressed = ["EXT_meshopt_compression", "KHR_meshopt_compression"]
                .iter()
                .any(|name| view.path(&["extensions", name]).is_some());
            return Err(if compressed { COMPRESSED } else { ELSEWHERE }.into());
        }
        let start = view.index("byteOffset")?.unwrap_or(0) as u64;
        let len = view.index("byteLength")?.ok_or(DAMAGED)? as u64;
        let stride = view.index("byteStride")?.filter(|&stride| stride != 0);
        let stride = stride.unwrap_or(size);
        if stride < size {
            return Err(DAMAGED.into());
        }
        // The last value needs its own bytes only, not a whole stride.
        let needed = (count.saturating_sub(1) as u64)
            .checked_mul(stride as u64)
            .and_then(|n| n.checked_add(size as u64))
            .and_then(|n| n.checked_add(offset as u64));
        let end = start.checked_add(len).ok_or(DAMAGED)?;
        if needed.is_none_or(|needed| needed > len) || end > self.data_len {
            return Err(DAMAGED.into());
        }
        let at = self.data_at + start + offset as u64;
        Ok((check_span(at, 0, 0, self.len)?, stride))
    }

    /// `widths` are the numbers of components that make sense for its use.
    fn accessor(&self, id: usize, widths: &[usize]) -> Result<Accessor, String> {
        // Keeps the search in each lookup short.
        const MAX_SPARSE: usize = 65_536;
        let json = self.item("accessors", id)?;
        let scalar = |json: &Json| -> Result<Scalar, String> {
            Ok(match json.index("componentType")? {
                Some(5120) => Scalar::I8,
                Some(5121) => Scalar::U8,
                Some(5122) => Scalar::I16,
                Some(5123) => Scalar::U16,
                Some(5125) => Scalar::U32,
                Some(5126) => Scalar::F32,
                _ => return Err(DAMAGED.into()),
            })
        };
        let kind = scalar(json)?;
        let width = match json.text("type") {
            Some("SCALAR") => 1,
            Some("VEC2") => 2,
            Some("VEC3") => 3,
            Some("VEC4") => 4,
            Some("MAT4") => 16,
            _ => return Err(DAMAGED.into()),
        };
        let count = json.index("count")?.ok_or(DAMAGED)?;
        if count == 0 || !widths.contains(&width) {
            return Err(DAMAGED.into());
        }
        let size = width * kind.size();
        let sparse = match json.get("sparse") {
            None => None,
            Some(sparse) => {
                let changed = sparse.index("count")?.ok_or(DAMAGED)?;
                if changed > MAX_SPARSE {
                    return Err("The way this model stores its shape is not supported.".into());
                }
                let place = |name: &str, size: usize| -> Result<usize, String> {
                    let json = sparse.get(name).ok_or(DAMAGED)?;
                    let view = json.index("bufferView")?.ok_or(DAMAGED)?;
                    let offset = json.index("byteOffset")?.unwrap_or(0);
                    let (at, stride) = self.span(view, offset, changed, size)?;
                    Ok((stride == size).then_some(at).ok_or(DAMAGED)?)
                };
                let indices = scalar(sparse.get("indices").ok_or(DAMAGED)?)?;
                if !matches!(indices, Scalar::U8 | Scalar::U16 | Scalar::U32) {
                    return Err(DAMAGED.into());
                }
                Some(Sparse {
                    count: changed,
                    indices_at: place("indices", indices.size())?,
                    indices,
                    values_at: place("values", size)?,
                })
            }
        };
        let (at, stride) = match json.index("bufferView")? {
            Some(view) => {
                let offset = json.index("byteOffset")?.unwrap_or(0);
                let (at, stride) = self.span(view, offset, count, size)?;
                (Some(at), stride)
            }
            None if sparse.is_some() => (None, size),
            None => return Err("This model leaves out part of its shape.".into()),
        };
        Ok(Accessor {
            id,
            at,
            stride,
            kind,
            width,
            normalized: matches!(json.get("normalized"), Some(Json::Bool(true))),
            count,
            sparse,
        })
    }

    /// The accessor an attribute names, holding one value for each vertex.
    fn attribute(
        &self,
        attributes: &Json,
        name: &str,
        widths: &[usize],
        vertices: usize,
    ) -> Result<Option<Accessor>, String> {
        let Some(id) = attributes.index(name)? else {
            return Ok(None);
        };
        let accessor = self.accessor(id, widths)?;
        if accessor.count != vertices {
            return Err(DAMAGED.into());
        }
        Ok(Some(accessor))
    }

    fn plan(&self) -> Result<Glb, String> {
        let nodes = self.root.list("nodes");
        if nodes.len() > MAX_NODES {
            return Err(TOO_MANY_PARTS.into());
        }
        let mut has_parent = vec![false; nodes.len()];
        for child in nodes.iter().flat_map(|node| node.list("children")) {
            let slot = child.whole().and_then(|child| has_parent.get_mut(child));
            // A second parent, which also keeps the walk's list to the nodes.
            if std::mem::replace(slot.ok_or(DAMAGED)?, true) {
                return Err(DAMAGED.into());
            }
        }
        let roots = || (0..nodes.len()).filter(|&i| !has_parent[i]);
        let start = match self.root.list("scenes") {
            [] => roots().collect(),
            _ => {
                let scene = self.root.index("scene")?.unwrap_or(0);
                let list = self.item("scenes", scene)?.list("nodes");
                // Longer than the nodes themselves, it names one twice.
                if list.len() > nodes.len() {
                    return Err(DAMAGED.into());
                }
                let list: Option<Vec<usize>> = list.iter().map(Json::whole).collect();
                list.ok_or(DAMAGED)?
            }
        };
        let mut places = vec![None; nodes.len()];
        let mut shown = Vec::new();
        self.walk(start, &mut places, |node| shown.push(node))?;
        // A joint may stand outside the scene.
        let rest = roots().filter(|&i| places[i].is_none()).collect();
        self.walk(rest, &mut places, |_| {})?;

        let mut glb = Glb {
            draws: Vec::new(),
            skins: BTreeMap::new(),
            triangles: 0,
        };
        let mut work = 0;
        for id in shown {
            let node = self.item("nodes", id)?;
            let Some(mesh) = node.index("mesh")? else {
                continue;
            };
            let mesh = self.item("meshes", mesh)?;
            let skin = node.index("skin")?;
            if let Some(id) = skin.filter(|id| !glb.skins.contains_key(id)) {
                let skin = self.skin(id, &places)?;
                work += skin.inverse.as_ref().map_or(0, Accessor::sort_work);
                if work > MAX_WORK {
                    return Err(TOO_MANY_PARTS.into());
                }
                glb.skins.insert(id, skin);
            }
            let place = places.get(id).copied().flatten().ok_or(DAMAGED)?;
            for primitive in mesh.list("primitives") {
                self.draw(primitive, (node, mesh), skin, place, &mut glb, &mut work)?;
            }
        }
        check_triangles(glb.triangles as u64)?;
        Ok(glb)
    }

    /// Finds where each node under `start` is. Every node has one parent at
    /// most, so meeting one twice means the file is damaged, and that also ends
    /// a cycle.
    fn walk(
        &self,
        start: Vec<usize>,
        places: &mut [Option<Matrix>],
        mut show: impl FnMut(usize),
    ) -> Result<(), String> {
        let mut open: Vec<(usize, Matrix, bool)> = start
            .into_iter()
            .rev()
            .map(|i| (i, IDENTITY, true))
            .collect();
        while let Some((id, parent, visible)) = open.pop() {
            let node = self.item("nodes", id)?;
            let slot = places.get_mut(id).ok_or(DAMAGED)?;
            if slot.is_some() {
                return Err(DAMAGED.into());
            }
            let place = compose(&parent, &node_matrix(node)?);
            *slot = Some(place);
            let hidden = node.path(&["extensions", "KHR_node_visibility", "visible"]);
            let visible = visible && !matches!(hidden, Some(Json::Bool(false)));
            if visible {
                show(id);
            }
            for child in node.list("children").iter().rev() {
                open.push((child.whole().ok_or(DAMAGED)?, place, visible));
            }
        }
        Ok(())
    }

    fn skin(&self, id: usize, places: &[Option<Matrix>]) -> Result<Skin, String> {
        let json = self.item("skins", id)?;
        let place = |joint: &Json| places.get(joint.whole()?).copied()?;
        let joints: Option<Vec<Matrix>> = json.list("joints").iter().map(place).collect();
        let joints = joints.ok_or(DAMAGED)?;
        let inverse = json.index("inverseBindMatrices")?;
        let inverse = inverse.map(|id| self.accessor(id, &[16])).transpose()?;
        if inverse.as_ref().is_some_and(|i| i.count < joints.len()) {
            return Err(DAMAGED.into());
        }
        Ok(Skin { joints, inverse })
    }

    fn draw(
        &self,
        primitive: &Json,
        (node, mesh): (&Json, &Json),
        skin: Option<usize>,
        place: Matrix,
        glb: &mut Glb,
        work: &mut usize,
    ) -> Result<(), String> {
        const MAX_SHAPES: usize = 32;
        const MAX_JOINT_SETS: usize = 4;
        /// Finding a shape's two accessors, in triangles.
        const SHAPE_WORK: usize = 20;
        // Points and lines are looked at too, so they count.
        *work += MAX_WORK / MAX_DRAWS;
        if *work > MAX_WORK {
            return Err(TOO_MANY_PARTS.into());
        }
        let mode = match primitive.index("mode")? {
            None | Some(4) => Mode::Triangles,
            Some(5) => Mode::Strip,
            Some(6) => Mode::Fan,
            Some(0..=3) => return Ok(()),
            _ => return Err(DAMAGED.into()),
        };
        let attributes = primitive.get("attributes").ok_or(DAMAGED)?;
        let Some(position) = attributes.index("POSITION")? else {
            return Ok(());
        };
        let position = self.accessor(position, &[3]).map_err(|error| {
            let draco = ["extensions", "KHR_draco_mesh_compression"];
            match primitive.path(&draco) {
                Some(_) => COMPRESSED.into(),
                None => error,
            }
        })?;
        let vertices = position.count;
        let indices = primitive.index("indices")?;
        let indices = indices.map(|id| self.accessor(id, &[1])).transpose()?;
        if let Some(indices) = &indices {
            if !matches!(indices.kind, Scalar::U8 | Scalar::U16 | Scalar::U32) {
                return Err(DAMAGED.into());
            }
        }
        let corners = indices.as_ref().map_or(vertices, |i| i.count);
        let triangles = mode.triangles(corners);
        glb.triangles = glb.triangles.saturating_add(triangles);
        if glb.triangles as u64 > MAX_TRIANGLES {
            return Err(TOO_LARGE.into());
        }

        let own = node.list("weights");
        let weights = if own.is_empty() {
            mesh.list("weights")
        } else {
            own
        };
        let targets = primitive.list("targets");
        // Every node that shares the mesh walks them again, unused ones too.
        *work += targets.len().min(weights.len());
        if *work > MAX_WORK {
            return Err(TOO_MANY_PARTS.into());
        }
        let mut shapes = Vec::new();
        for (target, weight) in targets.iter().zip(weights) {
            let weight = weight.number().ok_or(DAMAGED)?;
            if weight == 0.0 {
                continue;
            }
            if shapes.len() >= MAX_SHAPES {
                return Err(TOO_MANY_PARTS.into());
            }
            shapes.push((
                weight,
                self.attribute(target, "POSITION", &[3], vertices)?,
                self.attribute(target, "NORMAL", &[3], vertices)?,
            ));
        }
        let mut sets = Vec::new();
        if skin.is_some() {
            while let Some(joints) = self.attribute(
                attributes,
                &format!("JOINTS_{}", sets.len()),
                &[4],
                vertices,
            )? {
                let name = format!("WEIGHTS_{}", sets.len());
                let weights = self.attribute(attributes, &name, &[4], vertices)?;
                if !joints.kind.is_integer() || sets.len() >= MAX_JOINT_SETS {
                    return Err(DAMAGED.into());
                }
                sets.push((joints, as_part(weights.ok_or(DAMAGED)?)));
            }
        }
        let normal = self.attribute(attributes, "NORMAL", &[3], vertices)?;
        let colour = self.attribute(attributes, "COLOR_0", &[3, 4], vertices)?;
        *work += shapes.len() * SHAPE_WORK;
        *work += [
            indices.as_ref(),
            Some(&position),
            normal.as_ref(),
            colour.as_ref(),
        ]
        .into_iter()
        .chain(shapes.iter().flat_map(|(_, p, n)| [p.as_ref(), n.as_ref()]))
        .chain(sets.iter().flat_map(|(j, w)| [Some(j), Some(w)]))
        .flatten()
        .map(Accessor::sort_work)
        .sum::<usize>();
        if *work > MAX_WORK {
            return Err(TOO_MANY_PARTS.into());
        }
        let searched = [Some(&position), normal.as_ref(), colour.as_ref()];
        let searched = searched.iter().flatten().filter(|a| a.sparse.is_some());
        *work = (1 + shapes.len() + sets.len() + searched.count())
            .checked_mul(triangles)
            .and_then(|n| n.checked_add(*work))
            .filter(|&n| n <= MAX_WORK)
            .ok_or(TOO_LARGE)?;

        let (base, blend) = self.material(primitive)?;
        glb.draws.push(Draw {
            mode,
            corners,
            indices,
            position,
            normal,
            colour: colour.map(as_part),
            shapes,
            skin: skin.filter(|_| !sets.is_empty()).map(|id| (id, sets)),
            place,
            base,
            blend,
        });
        Ok(())
    }

    /// The base colour, and whether its alpha counts. Textures are not shown.
    fn material(&self, primitive: &Json) -> Result<([f64; 4], bool), String> {
        let Some(id) = primitive.index("material")? else {
            return Ok(([1.0; 4], false));
        };
        let material = self.item("materials", id)?;
        let older = material.path(&["extensions", "KHR_materials_pbrSpecularGlossiness"]);
        let colour = match (older, material.get("pbrMetallicRoughness")) {
            (Some(older), _) => older.numbers::<4>("diffuseFactor")?,
            (None, Some(usual)) => usual.numbers::<4>("baseColorFactor")?,
            (None, None) => None,
        };
        let blend = material.text("alphaMode") == Some("BLEND");
        Ok((colour.unwrap_or([1.0; 4]), blend))
    }
}

/// Colours and weights in whole numbers are always parts of one, whether or not
/// the exporter remembered to say so.
fn as_part(mut accessor: Accessor) -> Accessor {
    accessor.normalized = true;
    accessor
}

fn decode_glb(bytes: &[u8], glb: &Glb) -> Result<Mesh, String> {
    // Fine enough that no colour is off by more than its own rounding.
    let srgb: Vec<u8> = (0..=u16::MAX)
        .map(|step| {
            let c = f64::from(step) / 65_535.0;
            let c = if c <= 0.003_130_8 {
                c * 12.92
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            (c * 255.0).round() as u8
        })
        .collect();
    let mut sorted = HashSet::new();
    let mut check = |accessor: &Accessor| match &accessor.sparse {
        Some(sparse) if sorted.insert(accessor.id) => sparse.is_sorted(bytes, accessor.count),
        _ => true,
    };
    let mut skins = BTreeMap::new();
    for (id, skin) in &glb.skins {
        if !skin.inverse.iter().all(&mut check) {
            return Err(DAMAGED.into());
        }
        let mut joints = Vec::with_capacity(skin.joints.len());
        for (index, joint) in skin.joints.iter().enumerate() {
            joints.push(match &skin.inverse {
                Some(inverse) => {
                    let inverse = inverse.read::<16>(bytes, index).ok_or(DAMAGED)?;
                    compose(joint, &affine(inverse)?)
                }
                None => *joint,
            });
        }
        skins.insert(*id, joints);
    }
    let mut mesh = Mesh::new(glb.triangles, false);
    for draw in &glb.draws {
        let shapes = draw.shapes.iter().flat_map(|(_, p, n)| [p, n]).flatten();
        let sets = draw.skin.iter().flat_map(|(_, sets)| sets);
        let used = (draw.indices.iter().chain([&draw.position]))
            .chain(&draw.normal)
            .chain(&draw.colour)
            .chain(shapes)
            .chain(sets.flat_map(|(joints, weights)| [joints, weights]));
        if !used.into_iter().all(&mut check) {
            return Err(DAMAGED.into());
        }
        let joints = draw.skin.as_ref().and_then(|(id, _)| skins.get(id));
        let joints = joints.map_or(&[][..], Vec::as_slice);
        let vertex = |index: usize| draw.vertex(bytes, index, joints, &srgb);
        // Shared vertices are worked out once, unless most of them are unused.
        let shared: Option<Vec<Option<Vertex>>> = match &draw.indices {
            Some(_) if draw.position.count <= draw.corners => {
                Some((0..draw.position.count).map(vertex).collect())
            }
            _ => None,
        };
        for triangle in 0..draw.mode.triangles(draw.corners) {
            let corner = |nth_corner: usize| {
                let index = match &draw.indices {
                    Some(indices) => indices.read::<1>(bytes, nth_corner)?[0] as usize,
                    None => nth_corner,
                };
                match &shared {
                    Some(shared) => shared.get(index).copied().flatten(),
                    None => vertex(index),
                }
            };
            let corners = draw.mode.corners(triangle).map(corner);
            let [Some(a), Some(mut b), Some(mut c)] = corners else {
                return Err(DAMAGED.into());
            };
            if a.mirrored {
                std::mem::swap(&mut b, &mut c);
            }
            let normals = draw.normal.as_ref();
            mesh.push(
                [a.position, b.position, c.position],
                normals.map(|_| [a.normal, b.normal, c.normal]),
                [a.colour, b.colour, c.colour],
            );
        }
    }
    Ok(mesh)
}

#[derive(Clone, Copy)]
struct Vertex {
    position: [f32; 3],
    normal: [f64; 3],
    colour: [u8; 4],
    mirrored: bool,
}

impl Draw {
    /// `None` when the file has no such vertex or joint.
    fn vertex(&self, bytes: &[u8], index: usize, joints: &[Matrix], srgb: &[u8]) -> Option<Vertex> {
        let mut position: [f64; 3] = self.position.read(bytes, index)?;
        let mut normal: [f64; 3] = match &self.normal {
            Some(normal) => normal.read(bytes, index)?,
            None => [0.0; 3],
        };
        for (weight, positions, normals) in &self.shapes {
            for (base, offsets) in [(&mut position, positions), (&mut normal, normals)] {
                if let Some(offsets) = offsets {
                    let offset: [f64; 3] = offsets.read(bytes, index)?;
                    for (value, by) in base.iter_mut().zip(offset) {
                        *value += weight * by;
                    }
                }
            }
        }
        let place = match &self.skin {
            Some((_, sets)) => blend_joints(bytes, index, joints, sets)?,
            None => self.place,
        };
        let (normal, mirrored) = turn_normal(&place, normal);

        let mut colour = self.base;
        if let Some(accessor) = &self.colour {
            let mut own: [f64; 4] = accessor.read(bytes, index)?;
            if accessor.width == 3 {
                own[3] = 1.0;
            }
            for (value, by) in colour.iter_mut().zip(own) {
                *value *= by;
            }
        }
        let [r, g, b, a] = colour;
        // The casts send everything outside the range to its nearer end.
        let shown = |c: f64| srgb.get(usize::from((c * 65_535.0).round() as u16));
        let alpha = if self.blend {
            (a * 255.0).round() as u8
        } else {
            255
        };
        Some(Vertex {
            position: transform(&place, position).map(|c| c as f32),
            normal,
            colour: [*shown(r)?, *shown(g)?, *shown(b)?, alpha],
            mirrored,
        })
    }
}

/// Where the skin takes a vertex as the skeleton stands in the file, which is
/// what a viewer shows before any animation runs.
fn blend_joints(
    bytes: &[u8],
    index: usize,
    joints: &[Matrix],
    sets: &[(Accessor, Accessor)],
) -> Option<Matrix> {
    let mut out: Matrix = [[0.0; 4]; 3];
    let mut total = 0.0;
    for (ids, weights) in sets {
        let ids: [f64; 4] = ids.read(bytes, index)?;
        let weights: [f64; 4] = weights.read(bytes, index)?;
        for (id, weight) in ids.into_iter().zip(weights) {
            if weight == 0.0 {
                continue;
            }
            let joint = joints.get(id as usize)?;
            total += weight;
            for (value, by) in out.iter_mut().flatten().zip(joint.iter().flatten()) {
                *value += weight * by;
            }
        }
    }
    if total == 0.0 {
        return joints.first().copied();
    }
    Some(out.map(|row| row.map(|c| c / total)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(bytes: &[u8]) -> bool {
        let mut reader = std::io::Cursor::new(bytes);
        can_decode(&mut Source::new(&mut reader).unwrap(), "")
    }

    /// Whatever decodes must have been offered, and must be whole.
    fn look(bytes: &[u8]) -> Result<Mesh, String> {
        let found = decode(bytes, "");
        if let Ok(mesh) = &found {
            assert!(offered(bytes));
            assert_eq!(mesh.positions.len() % 9, 0);
            assert_eq!(mesh.normals.len(), mesh.positions.len());
            assert_eq!(mesh.colors.len() * 3, mesh.positions.len() * 4);
            let numbers = mesh.positions.iter().chain(&mesh.normals);
            assert!(numbers.into_iter().all(|v| v.is_finite()));
        }
        found
    }

    fn floats(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn put(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    const UP: [f32; 9] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0];
    const CORNER: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    // ---- Fixtures ----

    fn stl(triangles: &[[f32; 12]]) -> Vec<u8> {
        let mut out = vec![0; 80];
        out.extend((triangles.len() as u32).to_le_bytes());
        for triangle in triangles {
            out.extend(floats(triangle));
            out.extend([0, 0]);
        }
        out
    }

    fn one_facet(normal: [f32; 3]) -> [f32; 12] {
        let mut out = [0.0; 12];
        out[..3].copy_from_slice(&normal);
        out[3..].copy_from_slice(&CORNER);
        out
    }

    /// A square and a triangle over it, with the faces first, properties out of
    /// order and a list to skip.
    fn ply(big: bool) -> Vec<u8> {
        let order = if big { "big" } else { "little" };
        let mut out = format!(
            "ply\nformat binary_{order}_endian 1.0\ncomment made here\n\
             element face 2\nproperty list uchar float texcoord\n\
             property list uchar ushort vertex_indices\n\
             element vertex 4\nproperty uchar blue\nproperty float z\nproperty double x\n\
             property short y\nproperty uchar green\nproperty uchar red\nend_header\n"
        )
        .into_bytes();
        let mut push = |raw: &[u8]| {
            let turned: Vec<u8> = raw.iter().rev().copied().collect();
            out.extend(if big { &turned[..] } else { raw });
        };
        push(&[1]);
        push(&0.5f32.to_le_bytes());
        push(&[4]);
        for index in 0..4u16 {
            push(&index.to_le_bytes());
        }
        push(&[0]);
        push(&[3]);
        for index in [0u16, 1, 2] {
            push(&index.to_le_bytes());
        }
        for (x, y, shade) in [(0, 0, 10), (2, 0, 20), (2, 2, 30), (0, 2, 40)] {
            push(&[shade + 2]);
            push(&5.0f32.to_le_bytes());
            push(&f64::from(x).to_le_bytes());
            push(&(y as i16).to_le_bytes());
            push(&[shade + 1]);
            push(&[shade]);
        }
        out
    }

    fn md2() -> Vec<u8> {
        let mut out = vec![0; 68];
        out[..4].copy_from_slice(b"IDP2");
        let fields = [(4, 8), (24, 3), (32, 1), (40, 1), (52, 68), (56, 80)];
        for (at, value) in fields {
            put(&mut out, at, value);
        }
        // Clockwise from above, as Quake has it.
        out.extend([0u16, 2, 1, 0, 0, 0].iter().flat_map(|i| i.to_le_bytes()));
        out.extend(floats(&[0.5, 1.0, 2.0, 1.0, 2.0, 3.0]));
        out.extend([0; 16]);
        out.extend([0, 0, 0, 0, 2, 0, 0, 0, 0, 3, 0, 0]);
        out
    }

    fn md3() -> Vec<u8> {
        let mut out = vec![0; 108];
        out[..4].copy_from_slice(b"IDP3");
        for (at, value) in [(4, 15), (76, 1), (84, 1), (100, 108)] {
            put(&mut out, at, value);
        }
        let mut surface = vec![0; 108];
        surface[..4].copy_from_slice(b"IDP3");
        for (at, value) in [(72, 1), (80, 3), (84, 1), (88, 108), (100, 120), (104, 144)] {
            put(&mut surface, at, value);
        }
        surface.extend([0u32, 2, 1].iter().flat_map(|i| i.to_le_bytes()));
        for [x, y, z] in [[0i16, 0, 64], [64, 0, 64], [0, 128, 64]] {
            surface.extend([x, y, z].iter().flat_map(|c| c.to_le_bytes()));
            // A quarter turn down from straight up, then a quarter turn round.
            surface.extend([64, 64]);
        }
        out.extend(surface);
        out
    }

    fn chunk(id: u16, body: &[&[u8]]) -> Vec<u8> {
        let body = body.concat();
        let mut out = id.to_le_bytes().to_vec();
        out.extend((body.len() as u32 + 6).to_le_bytes());
        out.extend(body);
        out
    }

    fn studio(extra: &[u8]) -> Vec<u8> {
        let colour = chunk(0x0011, &[&[10, 20, 30]]);
        let half = chunk(0x0030, &[&[40, 0]]);
        let material = chunk(
            0xAFFF,
            &[
                &chunk(0xA000, &[b"glass\0"]),
                &chunk(0xA020, &[&colour]),
                &chunk(0xA050, &[&half]),
                extra,
            ],
        );
        let used = chunk(0x4130, &[b"glass\0", &[1, 0, 1, 0]]);
        let points = [&CORNER[..], &[0.0, 0.0, 1.0]].concat();
        let faces: Vec<u8> = [0u16, 1, 2, 7, 0, 2, 3, 7]
            .iter()
            .flat_map(|i| i.to_le_bytes())
            .collect();
        let shape = chunk(
            0x4100,
            &[
                &chunk(0x4110, &[&[4, 0], &floats(&points)]),
                &chunk(0x4120, &[&[2, 0], &faces, &used]),
            ],
        );
        let object = chunk(0x4000, &[b"box\0", &shape]);
        let version = chunk(0x0002, &[&[3, 0, 0, 0]]);
        chunk(0x4D4D, &[&version, &chunk(0x3D3D, &[&material, &object])])
    }

    fn glb(json: &str, data: &[u8]) -> Vec<u8> {
        let mut json = json.as_bytes().to_vec();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut data = data.to_vec();
        data.resize(data.len().next_multiple_of(4), 0);
        let total = 28 + json.len() + data.len();
        let mut out = b"glTF\x02\0\0\0".to_vec();
        out.extend((total as u32).to_le_bytes());
        out.extend((json.len() as u32).to_le_bytes());
        out.extend(b"JSON");
        out.extend(json);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(b"BIN\0");
        out.extend(data);
        out
    }

    /// One primitive under one node, over a list of `(accessor, data)`; each
    /// has a buffer view of its own with the same number.
    fn scene(node: &str, primitive: &str, more: &str, parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let (mut data, mut views, mut accessors) = (Vec::new(), Vec::new(), Vec::new());
        for (index, (accessor, raw)) in parts.iter().enumerate() {
            let (at, len) = (data.len(), raw.len());
            views.push(format!(
                r#"{{"buffer":0,"byteOffset":{at},"byteLength":{len}}}"#
            ));
            accessors.push(format!(r#"{{"bufferView":{index},{accessor}}}"#));
            data.extend(raw);
        }
        let (len, views, accessors) = (data.len(), views.join(","), accessors.join(","));
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"mesh":0{node}}}],"meshes":[{{"primitives":[{{{primitive}}}]}}],
            "buffers":[{{"byteLength":{len}}}],"bufferViews":[{views}],
            "accessors":[{accessors}]{more}}}"#
        );
        glb(&json, &data)
    }

    const POINTS: &str = r#""componentType":5126,"type":"VEC3","count":3"#;

    fn plain_glb() -> Vec<u8> {
        scene(
            r#","translation":[1,2,3],"scale":[2,2,2]"#,
            r#""attributes":{"POSITION":0,"NORMAL":1,"COLOR_0":2},"indices":3,"material":0"#,
            r#","materials":[{"alphaMode":"BLEND",
                "pbrMetallicRoughness":{"baseColorFactor":[1,0.5,0,0.5]}}]"#,
            &[
                (POINTS, floats(&CORNER)),
                (POINTS, floats(&UP)),
                (
                    r#""componentType":5121,"normalized":true,"type":"VEC4","count":3"#,
                    [[255; 4], [0, 0, 0, 255], [255; 4]].concat(),
                ),
                (
                    r#""componentType":5121,"type":"SCALAR","count":3"#,
                    vec![0, 1, 2, 0],
                ),
            ],
        )
    }

    /// Two joints, the second one moved up by a node of its own, and a shape
    /// change that is half on.
    fn posed_glb() -> Vec<u8> {
        let mut data = floats(&CORNER);
        data.extend(floats(&[0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        data.extend([0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0]);
        data.extend(floats(&[
            1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0,
        ]));
        for x in [0.0, -1.0] {
            data.extend(floats(&[
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, x, 0.0, 0.0, 1.0,
            ]));
        }
        let json = r#"{"nodes":[{"mesh":0,"skin":0,"translation":[9,9,9],"weights":[0.5]},
            {"children":[2]},{"translation":[1,0,5]}],
            "scenes":[{"nodes":[0,1]}],"skins":[{"joints":[1,2],"inverseBindMatrices":4}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0,"JOINTS_0":2,"WEIGHTS_0":3},
                "targets":[{"POSITION":1}]}]}],
            "buffers":[{"byteLength":260}],
            "bufferViews":[{"buffer":0,"byteLength":260}],
            "accessors":[
            {"bufferView":0,"componentType":5126,"type":"VEC3","count":3},
            {"bufferView":0,"byteOffset":36,"componentType":5126,"type":"VEC3","count":3},
            {"bufferView":0,"byteOffset":72,"componentType":5121,"type":"VEC4","count":3},
            {"bufferView":0,"byteOffset":84,"componentType":5126,"type":"VEC4","count":3},
            {"bufferView":0,"byteOffset":132,"componentType":5126,"type":"MAT4","count":2}]}"#;
        glb(json, &data)
    }

    fn sparse_glb() -> Vec<u8> {
        let mut data = vec![1, 2, 0, 0];
        data.extend(floats(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        let json = r#"{"nodes":[{"mesh":0}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
            "buffers":[{"byteLength":28}],
            "bufferViews":[{"buffer":0,"byteLength":2},
                {"buffer":0,"byteOffset":4,"byteLength":24}],
            "accessors":[{"componentType":5126,"type":"VEC3","count":3,"sparse":{"count":2,
                "indices":{"bufferView":0,"componentType":5121},
                "values":{"bufferView":1}}}]}"#;
        glb(json, &data)
    }

    fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            (
                "stl",
                stl(&[one_facet([0.0; 3]), one_facet([0.0, 0.0, 1.0])]),
            ),
            ("ply", ply(false)),
            ("ply big", ply(true)),
            ("md2", md2()),
            ("md3", md3()),
            ("3ds", studio(&[])),
            ("glb", plain_glb()),
            ("glb posed", posed_glb()),
            ("glb sparse", sparse_glb()),
        ]
    }

    // ---- Exact values ----

    #[test]
    fn stl_triangles() {
        let gone = [f32::NAN; 12];
        let mut hole = one_facet([0.0; 3]);
        hole[5] = f32::INFINITY;
        // A normal that is empty or wrong gives way to the triangle itself.
        let facets = [one_facet([0.0; 3]), hole, one_facet([1.0, 0.0, 0.0])];
        let mesh = look(&stl(&facets)).unwrap();
        assert_eq!(mesh.positions, [CORNER, CORNER].concat());
        assert_eq!(mesh.normals, [UP, UP].concat());
        assert_eq!(mesh.colors, [255; 24]);
        assert!(mesh.z_up);
        assert!(look(&stl(&[gone])).is_err());
        let mut long = stl(&facets);
        long.push(0);
        assert!(!offered(&long));
    }

    #[test]
    fn ply_polygons_in_either_byte_order() {
        for big in [false, true] {
            let mesh = look(&ply(big)).unwrap();
            let (a, b, c, d) = (
                [0.0, 0.0, 5.0],
                [2.0, 0.0, 5.0],
                [2.0, 2.0, 5.0],
                [0.0, 2.0, 5.0],
            );
            assert_eq!(mesh.positions, [a, b, c, a, c, d, a, b, c].concat());
            assert_eq!(mesh.normals, [UP; 3].concat());
            assert_eq!(mesh.colors[..8], [10, 11, 12, 255, 20, 21, 22, 255]);
            assert_eq!(mesh.colors[20..24], [40, 41, 42, 255]);
            assert!(!mesh.z_up);
        }
    }

    #[test]
    fn ply_headers() {
        let body = |header: &str| {
            let mut out = header.as_bytes().to_vec();
            out.extend(floats(&CORNER));
            out.extend([3, 0, 1, 2, 9, 8, 7]);
            out
        };
        let header = "ply\nformat binary_little_endian 1.0\nelement vertex 3\n\
            property float x\nproperty float y\nproperty float z\nelement face 1\n\
            property list uchar uchar vertex_index\nproperty uchar red\n\
            property uchar green\nproperty uchar blue\nend_header\n";
        for ending in ["\n", "\r\n", "\r"] {
            let mesh = look(&body(&header.replace('\n', ending))).unwrap();
            assert_eq!(mesh.positions, CORNER);
            assert_eq!(mesh.colors[..4], [9, 8, 7, 255]);
        }
        for (from, to, says) in [
            ("binary_little_endian", "ascii", "stored as text"),
            ("face 1", "face 0", "points without surfaces"),
            ("face 1", "face 2000001", "too many triangles"),
            ("vertex 3", "vertex 4000000000", "ends before"),
            ("vertex 3", "vertex 18446744073709551615", "ends before"),
            ("float x", "float w", "stores its points"),
            ("list uchar uchar", "list float uchar", "damaged"),
            ("end_header", "end", "damaged"),
        ] {
            let error = look(&body(&header.replace(from, to))).unwrap_err();
            assert!(error.contains(says), "{to}: {error}");
        }
    }

    /// Work a small file repeats through sharing. Before it was counted these
    /// took from 3 to 41 seconds in a release build.
    #[test]
    fn shared_parts_are_charged_each_time() {
        let shared = |primitive: &str, nodes: usize, accessors: &str, views: &str| {
            let list = |item: &str| vec![item; nodes].join(",");
            let shown: Vec<String> = (0..nodes).map(|i| i.to_string()).collect();
            let json = format!(
                r#"{{"scenes":[{{"nodes":[{}]}}],"nodes":[{}],"meshes":[{{{primitive}}}],
                "buffers":[{{"byteLength":786432}}],
                "bufferViews":[{{"buffer":0,"byteLength":36}}{views}],
                "accessors":[{{"bufferView":0,{POINTS}}}{accessors}]}}"#,
                shown.join(","),
                list(r#"{"mesh":0}"#),
            );
            let mut data = floats(&CORNER);
            data.resize(786_432, 0);
            look(&glb(&json, &data))
        };
        let morphs = |target: &str, weight: &str, count: usize| {
            format!(
                r#""weights":[{}],"primitives":[{{"attributes":{{"POSITION":0}},"targets":[{}]}}]"#,
                vec![weight; count].join(","),
                vec![target; count].join(",")
            )
        };
        // Shapes that are off, shapes that are on, and a long sparse list.
        let off = morphs("{}", "0", 5_000);
        let on = morphs(r#"{"POSITION":0,"NORMAL":0}"#, "1", 32);
        let sparse = r#""primitives":[{"attributes":{"POSITION":1},"indices":2}]"#;
        let accessors = r#",{"componentType":5126,"type":"VEC3","count":65536,
            "sparse":{"count":65536,"indices":{"bufferView":1,"componentType":5123},
                "values":{"bufferView":2}}},
            {"bufferView":0,"componentType":5121,"type":"SCALAR","count":3}"#;
        let views = r#",{"buffer":0,"byteLength":131072},{"buffer":0,"byteLength":786432}"#;
        assert!(shared(&off, 100, "", "").is_ok());
        assert!(shared(&on, 100, "", "").is_ok());
        let error = shared(&off, 2_000, "", "").unwrap_err();
        assert_eq!(error, TOO_MANY_PARTS);
        let error = shared(&on, 8_000, "", "").unwrap_err();
        assert_eq!(error, TOO_MANY_PARTS);
        let error = shared(sparse, 1_000, accessors, views).unwrap_err();
        assert_eq!(error, TOO_MANY_PARTS);
    }

    #[test]
    fn an_empty_facet_with_no_normal_does_not_hide_an_stl() {
        let mut first = one_facet([0.0; 3]);
        first[..3].fill(f32::NAN);
        let mesh = look(&stl(&[first, one_facet([0.0; 3])])).unwrap();
        assert_eq!(mesh.positions.len(), 18);
    }

    #[test]
    fn quake_models() {
        let mesh = look(&md2()).unwrap();
        let expected = [1.0, 2.0, 3.0, 2.0, 2.0, 3.0, 1.0, 5.0, 3.0];
        let (last, rest) = expected.split_at(3);
        assert_eq!(mesh.positions, [rest, last].concat());
        assert_eq!(mesh.normals, UP);
        assert!(mesh.z_up);

        let mesh = look(&md3()).unwrap();
        let expected = [1.0, 0.0, 1.0, 0.0, 2.0, 1.0, 0.0, 0.0, 1.0];
        assert_eq!(mesh.positions, expected);
        for (found, expected) in mesh.normals.iter().zip([0.0, 1.0, 0.0].iter().cycle()) {
            assert!((found - expected).abs() < 1.0e-6);
        }

        for (at, value) in [(4, 7), (24, 0), (32, 2_000_001), (40, 0), (52, u32::MAX)] {
            let mut bad = md2();
            put(&mut bad, at, value);
            assert!(!offered(&bad), "{at}");
        }
        let mut bad = md2();
        bad[68] = 3;
        assert_eq!(look(&bad).unwrap_err(), DAMAGED);
    }

    #[test]
    fn studio_objects_and_materials() {
        let mesh = look(&studio(&[])).unwrap();
        let second = [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        assert_eq!(mesh.positions, [CORNER, second].concat());
        assert_eq!(mesh.normals[9..12], [1.0, 0.0, 0.0]);
        assert_eq!(mesh.colors[..12], [255; 12]);
        assert_eq!(mesh.colors[12..16], [10, 20, 30, 153]);
        let textured = look(&studio(&chunk(0xA200, &[]))).unwrap();
        assert_eq!(textured.colors[12..16], [255, 255, 255, 153]);
    }

    #[test]
    fn glb_transforms_and_colours() {
        let mesh = look(&plain_glb()).unwrap();
        assert_eq!(
            mesh.positions,
            [1.0, 2.0, 3.0, 3.0, 2.0, 3.0, 1.0, 4.0, 3.0]
        );
        assert_eq!(mesh.normals, UP);
        // Half of the light is 188 of 255 to the eye.
        assert_eq!(mesh.colors[..4], [255, 188, 0, 128]);
        assert_eq!(mesh.colors[4..8], [0, 0, 0, 128]);
        assert!(!mesh.z_up);
    }

    #[test]
    fn glb_mirrors_keep_the_outside_out() {
        let of = |node: &str, primitive: &str| {
            let parts = [(POINTS, floats(&CORNER)), (POINTS, floats(&UP))];
            look(&scene(node, primitive, "", &parts)).unwrap()
        };
        let mirror = r#","matrix":[-1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1]"#;
        for primitive in [
            r#""attributes":{"POSITION":0}"#,
            r#""attributes":{"POSITION":0,"NORMAL":1}"#,
        ] {
            let mesh = of(mirror, primitive);
            let expected = [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0];
            assert_eq!(mesh.positions, expected);
            assert_eq!(mesh.normals, UP);
        }
        // A quarter turn about X takes up to towards -Y.
        let turned = of(
            r#","rotation":[0.70710678,0,0,0.70710678]"#,
            r#""attributes":{"POSITION":0,"NORMAL":1}"#,
        );
        assert!((turned.normals[1] + 1.0).abs() < 1.0e-6);
        assert!((turned.positions[8] - 1.0).abs() < 1.0e-6);
    }

    #[test]
    fn glb_strips_fans_and_strides() {
        let quad = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
        ];
        let of = |mode: u32| {
            let accessor = POINTS.replace("\"count\":3", "\"count\":4");
            let primitive = format!(r#""attributes":{{"POSITION":0}},"mode":{mode}"#);
            let parts = [(&*accessor, floats(&quad.concat()))];
            look(&scene("", &primitive, "", &parts))
        };
        let expected = |order: [usize; 6]| order.map(|i| quad[i]).concat();
        assert_eq!(of(4).unwrap().positions, expected([0, 1, 2, 0, 0, 0])[..9]);
        assert_eq!(of(5).unwrap().positions, expected([0, 1, 2, 1, 3, 2]));
        assert_eq!(of(6).unwrap().positions, expected([0, 1, 2, 0, 2, 3]));
        assert_eq!(of(1).unwrap_err(), NO_SURFACES);
        assert_eq!(of(7).unwrap_err(), DAMAGED);

        // Signed bytes in steps of four, as quantized meshes have them.
        let json = r#"{"nodes":[{"mesh":0}],"extensionsRequired":["KHR_mesh_quantization"],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
            "buffers":[{"byteLength":12}],
            "bufferViews":[{"buffer":0,"byteLength":11,"byteStride":4}],
            "accessors":[{"bufferView":0,"componentType":5120,"normalized":true,
                "type":"VEC3","count":3}]}"#;
        let data = [0, 0, 0, 99, 127, 0, 0, 99, 0, 0x81, 0, 99];
        let mesh = look(&glb(json, &data)).unwrap();
        assert_eq!(
            mesh.positions,
            [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -1.0, 0.0]
        );
    }

    #[test]
    fn glb_skins_shapes_and_sparse_values() {
        // The node with a skin does not move it; its joints do.
        let mesh = look(&posed_glb()).unwrap();
        assert_eq!(
            mesh.positions,
            [0.0, 0.0, 2.0, 1.0, 0.0, 5.0, 0.0, 1.0, 2.5]
        );
        let mesh = look(&sparse_glb()).unwrap();
        assert_eq!(mesh.positions, CORNER);
        assert_eq!(mesh.normals, UP);
        let mut bad = sparse_glb();
        let data = bad.len() - 28;
        bad[data] = 2;
        assert_eq!(look(&bad).unwrap_err(), DAMAGED);
    }

    #[test]
    fn glb_refusals() {
        let with = |from: &str, to: &str| {
            let bytes = plain_glb();
            let end = 20 + field::u32le(&bytes, 12).unwrap() as usize;
            let json = std::str::from_utf8(&bytes[20..end]).unwrap();
            assert!(json.contains(from));
            look(&glb(&json.replacen(from, to, 1), &bytes[end + 8..]))
        };
        let needs = |name: &str| format!(r#""extensionsRequired":["{name}"],"scene":0"#);
        for (from, to, says) in [
            (
                r#""scene":0"#,
                &*needs("KHR_draco_mesh_compression"),
                COMPRESSED,
            ),
            (
                r#""scene":0"#,
                &needs("EXT_meshopt_compression"),
                COMPRESSED,
            ),
            (
                r#""scene":0"#,
                &needs("EXT_mesh_gpu_instancing"),
                "needs a glTF extension",
            ),
            (
                r#""byteLength":88"#,
                r#""uri":"a.bin","byteLength":88"#,
                ELSEWHERE,
            ),
            (r#""buffer":0"#, r#""buffer":1"#, ELSEWHERE),
            (r#""bufferView":0,"#, "", "leaves out part"),
            (
                r#""mesh":0"#,
                r#""mesh":0,"children":[1]},{"children":[0]"#,
                DAMAGED,
            ),
            (r#""mesh":0"#, r#""mesh":0,"children":[0]"#, DAMAGED),
            (r#""mesh":0"#, r#""mesh":1"#, DAMAGED),
            (r#""count":3"#, r#""count":4"#, DAMAGED),
            (r#""count":3"#, r#""count":1e15"#, DAMAGED),
            (r#""byteOffset":0"#, r#""byteOffset":9e15"#, DAMAGED),
            (r#""indices":3"#, r#""indices":-1"#, DAMAGED),
            (r#""scene":0"#, r#""scene":1"#, DAMAGED),
        ] {
            let error = with(from, to).unwrap_err();
            assert!(error.contains(says), "{to}: {error}");
        }
        let hidden = r#""extensions":{"KHR_node_visibility":{"visible":false}},"mesh":0"#;
        assert_eq!(with(r#""mesh":0"#, hidden).unwrap_err(), NO_SURFACES);
        // Last of two equal names, an escaped name, and what may be left out.
        let twice = r#""mesh":7,"m\u0065sh":0,"extras":[null,true,"\ud83d\ude00"]"#;
        assert!(with(r#""mesh":0"#, twice).is_ok());
        assert!(with(r#""scene":0"#, &needs("KHR_materials_unlit")).is_ok());
    }

    #[test]
    fn many_uses_of_one_mesh_are_counted_before_drawing() {
        let nodes: Vec<String> = (0..2001).map(|_| r#"{"mesh":0}"#.into()).collect();
        let many = |count: usize| {
            let json = format!(
                r#"{{"nodes":[{}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
                "buffers":[{{"byteLength":36}}],"bufferViews":[{{"buffer":0,"byteLength":36}}],
                "accessors":[{{"componentType":5126,"type":"VEC3","count":{count},
                    "sparse":{{"count":0,"indices":{{"bufferView":0,"componentType":5121}},
                    "values":{{"bufferView":0}}}}}}]}}"#,
                nodes.join(",")
            );
            look(&glb(&json, &floats(&CORNER)))
        };
        assert_eq!(many(3).unwrap().positions.len(), 2001 * 9);
        assert_eq!(many(3000).unwrap_err(), TOO_LARGE);
        assert_eq!(many(9_000_000_000_000_000).unwrap_err(), TOO_LARGE);
    }

    #[test]
    fn a_model_of_too_many_nodes_or_one_named_twice_is_refused() {
        let model = |scene: &str, nodes: &str| {
            let json = format!(r#"{{{scene}"nodes":[{nodes}],"meshes":[]}}"#);
            look(&glb(&json, &[])).unwrap_err()
        };
        let nodes = |count: usize| vec!["{}"; count].join(",");
        assert_eq!(model("", &nodes(MAX_NODES)), NO_SURFACES);
        assert_eq!(model("", &nodes(MAX_NODES + 1)), TOO_MANY_PARTS);
        assert_eq!(model("", r#"{"children":[1,1]},{}"#), DAMAGED);
        assert_eq!(model(r#""scenes":[{"nodes":[0,0]}],"#, "{}"), DAMAGED);
    }

    #[test]
    fn only_a_large_description_waits_for_its_turn() {
        assert!(description_turn(LARGE_DESCRIPTION).is_none());
        let turn = description_turn(LARGE_DESCRIPTION + 1);
        assert!(turn.is_some());
        // While it is held a small one still does not ask, so it does not wait.
        assert!(description_turn(1).is_none());
    }

    #[test]
    fn json_is_bounded_and_strict() {
        let nested = |n: usize| "[".repeat(n) + &"]".repeat(n);
        assert!(parse_json(nested(64).as_bytes()).is_some());
        assert!(parse_json(nested(65).as_bytes()).is_none());
        assert!(parse_json(nested(1_000_000).as_bytes()).is_none());
        let long = |n: usize| format!("[{}0]", "0,".repeat(n));
        assert!(parse_json(long(999_998).as_bytes()).is_some());
        assert!(parse_json(long(999_999).as_bytes()).is_none());
        for bad in [
            "",
            "{",
            "{}{}",
            "[1,]",
            "{\"a\"}",
            "{\"a\":1,}",
            "\"\\q\"",
            "\"\\u12",
            "\"\\ud800x\"",
            "nul",
            "+1",
            "1e",
            "inf",
            "[1 2]",
        ] {
            assert!(parse_json(bad.as_bytes()).is_none(), "{bad}");
        }
        assert!(parse_json(b"\"\xFF\"").is_none());
        let text = parse_json(br#" "a\u00e9\ud83d\ude00\n" "#);
        assert!(matches!(text, Some(Json::Text(text)) if text == "a\u{E9}\u{1F600}\n"));
    }

    // ---- Damage ----

    #[test]
    fn cut_files_are_refused() {
        for (name, whole) in fixtures() {
            assert!(look(&whole).is_ok(), "{name}");
            for end in 0..whole.len() {
                assert!(look(&whole[..end]).is_err(), "{name} cut at {end}");
            }
        }
    }

    #[test]
    fn damaged_files_do_not_panic() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        for (_, whole) in fixtures() {
            for round in 0..600 {
                let mut bad = whole.clone();
                for _ in 0..1 + round % 3 {
                    let at = next() % bad.len();
                    match next() % 4 {
                        0 => bad[at] = next() as u8,
                        1 => bad[at] ^= 1 << (next() % 8),
                        2 => bad[at] = b'0' + (next() % 10) as u8,
                        _ => {
                            let end = (at + 4).min(bad.len());
                            bad[at..end].fill([0, 0x7F, 0x80, 0xFF][next() % 4]);
                        }
                    }
                }
                let _ = look(&bad);
            }
        }
    }
}
