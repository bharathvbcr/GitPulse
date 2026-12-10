//! Minimal, zero-dependency ISO/IEC 18004 Byte-mode QR code encoder (ECC-L)
//! and Unicode half-block terminal renderer for `wayloded relay pair`.

/// Encoded QR code matrix (dark = `true`, light = `false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    size: usize,
    modules: Vec<bool>,
}

impl QrMatrix {
    pub fn size(&self) -> usize {
        self.size
    }

    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }

    /// Renders the QR matrix using Unicode half-block characters (`▀`, `▄`, `█`, ` `)
    /// with a 2-module quiet zone for crisp terminal scanning.
    pub fn render_unicode(&self) -> String {
        let quiet = 2usize;
        let total = self.size + quiet * 2;
        let get = |x: usize, y: usize| -> bool {
            if x < quiet || y < quiet || x >= quiet + self.size || y >= quiet + self.size {
                false
            } else {
                self.is_dark(x - quiet, y - quiet)
            }
        };

        // Note: on dark terminal backgrounds, inverted polarity (light = full block)
        // scans best, while standard terminals with light backgrounds prefer dark = block.
        // We emit standard dark-module = ' ' / light-module = '█' (white quiet zone)
        // which scans reliably on dark terminal themes (macOS/Linux default dev terminals).
        let mut out = String::new();
        let mut y = 0;
        while y < total {
            for x in 0..total {
                let top_light = !get(x, y);
                let bot_light = if y + 1 < total { !get(x, y + 1) } else { true };
                let ch = match (top_light, bot_light) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                };
                out.push(ch);
            }
            out.push('\n');
            y += 2;
        }
        out
    }
}

/// Version parameters for ECC Level L (versions 1..=20).
/// Fields: (version, total_codewords, ec_per_block, g1_blocks, g1_data, g2_blocks, g2_data)
struct VersionSpec {
    version: u8,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
}

impl VersionSpec {
    const fn total_data_codewords(&self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }
}

// ISO/IEC 18004 Table 9 (Error Correction Level L, Versions 1..=20).
const VERSION_SPECS_L: &[VersionSpec] = &[
    VersionSpec {
        version: 1,
        ec_per_block: 7,
        g1_blocks: 1,
        g1_data: 19,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 2,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 34,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 3,
        ec_per_block: 15,
        g1_blocks: 1,
        g1_data: 55,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 4,
        ec_per_block: 20,
        g1_blocks: 1,
        g1_data: 80,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 5,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 108,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 6,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 7,
        ec_per_block: 20,
        g1_blocks: 2,
        g1_data: 78,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 8,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 97,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 9,
        ec_per_block: 30,
        g1_blocks: 2,
        g1_data: 116,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 10,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 2,
        g2_data: 69,
    },
    VersionSpec {
        version: 11,
        ec_per_block: 20,
        g1_blocks: 4,
        g1_data: 81,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 12,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 92,
        g2_blocks: 2,
        g2_data: 93,
    },
    VersionSpec {
        version: 13,
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 107,
        g2_blocks: 0,
        g2_data: 0,
    },
    VersionSpec {
        version: 14,
        ec_per_block: 30,
        g1_blocks: 3,
        g1_data: 115,
        g2_blocks: 1,
        g2_data: 116,
    },
    VersionSpec {
        version: 15,
        ec_per_block: 22,
        g1_blocks: 5,
        g1_data: 87,
        g2_blocks: 1,
        g2_data: 88,
    },
    VersionSpec {
        version: 16,
        ec_per_block: 24,
        g1_blocks: 5,
        g1_data: 98,
        g2_blocks: 1,
        g2_data: 99,
    },
    VersionSpec {
        version: 17,
        ec_per_block: 28,
        g1_blocks: 1,
        g1_data: 107,
        g2_blocks: 5,
        g2_data: 108,
    },
    VersionSpec {
        version: 18,
        ec_per_block: 30,
        g1_blocks: 5,
        g1_data: 120,
        g2_blocks: 1,
        g2_data: 121,
    },
    VersionSpec {
        version: 19,
        ec_per_block: 28,
        g1_blocks: 3,
        g1_data: 113,
        g2_blocks: 4,
        g2_data: 114,
    },
    VersionSpec {
        version: 20,
        ec_per_block: 28,
        g1_blocks: 3,
        g1_data: 107,
        g2_blocks: 5,
        g2_data: 108,
    },
];

/// Encodes `data` into an ISO/IEC 18004 Byte-mode QR code (ECC Level L).
pub fn encode_qr(data: &[u8]) -> Result<QrMatrix, String> {
    let spec = VERSION_SPECS_L
        .iter()
        .find(|s| {
            let count_bits = if s.version <= 9 { 8 } else { 16 };
            let header_bits = 4 + count_bits;
            let needed_bits = header_bits + data.len() * 8;
            needed_bits <= s.total_data_codewords() * 8
        })
        .ok_or_else(|| {
            format!(
                "QR payload ({} bytes) exceeds version 20-L capacity",
                data.len()
            )
        })?;

    let data_codewords = encode_byte_mode_codewords(data, spec);
    let interleaved = add_ec_and_interleave(&data_codewords, spec);

    let size = usize::from(spec.version) * 4 + 17;
    let mut is_function = vec![false; size * size];
    let mut base = vec![false; size * size];

    draw_function_patterns(spec.version, size, &mut base, &mut is_function);
    draw_codewords(size, &interleaved, &mut base, &is_function);

    // Evaluate all 8 mask patterns and pick the lowest penalty.
    let mut best_mask = 0u8;
    let mut best_penalty = u64::MAX;
    let mut best_modules = base.clone();

    for mask in 0u8..8 {
        let mut candidate = base.clone();
        apply_mask(size, mask, &mut candidate, &is_function);
        draw_format_bits(size, mask, &mut candidate);
        let penalty = compute_penalty(size, &candidate);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
            best_modules = candidate;
        }
    }
    let _ = best_mask;

    Ok(QrMatrix {
        size,
        modules: best_modules,
    })
}

/// Renders `payload` as a Unicode half-block QR code string for terminal output.
pub fn render_unicode_qr(payload: &str) -> Result<String, String> {
    Ok(encode_qr(payload.as_bytes())?.render_unicode())
}

fn encode_byte_mode_codewords(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let capacity_bits = spec.total_data_codewords() * 8;
    let mut bits = Vec::with_capacity(capacity_bits);

    // Mode indicator: Byte mode = 0100
    push_bits(&mut bits, 0b0100, 4);
    // Character count indicator: 8 bits for V1-9, 16 bits for V10-26
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    // Terminator (up to 4 zero bits)
    let rem = capacity_bits.saturating_sub(bits.len()).min(4);
    push_bits(&mut bits, 0, rem);
    // Pad to byte boundary
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    let mut codewords = Vec::with_capacity(spec.total_data_codewords());
    for chunk in bits.chunks(8) {
        let mut val = 0u8;
        for &bit in chunk {
            val = (val << 1) | u8::from(bit);
        }
        codewords.push(val);
    }
    // Alternating pad bytes 0xEC, 0x11
    let mut pad_idx = 0usize;
    while codewords.len() < spec.total_data_codewords() {
        codewords.push(if pad_idx.is_multiple_of(2) {
            0xEC
        } else {
            0x11
        });
        pad_idx += 1;
    }
    codewords
}

fn push_bits(bits: &mut Vec<bool>, val: u32, len: usize) {
    for i in (0..len).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D; // x^8 + x^4 + x^3 + x^2 + 1 (0x11D)
        }
        b >>= 1;
    }
    res
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[gen.len() - 1] = 0;
        for (r, &g) in rem.iter_mut().zip(gen.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn add_ec_and_interleave(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let gen = rs_generator(spec.ec_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.g1_blocks + spec.g2_blocks);

    let mut offset = 0usize;
    for _ in 0..spec.g1_blocks {
        let block = &data[offset..offset + spec.g1_data];
        offset += spec.g1_data;
        ec_blocks.push(rs_remainder(block, &gen));
        data_blocks.push(block);
    }
    for _ in 0..spec.g2_blocks {
        let block = &data[offset..offset + spec.g2_data];
        offset += spec.g2_data;
        ec_blocks.push(rs_remainder(block, &gen));
        data_blocks.push(block);
    }

    let max_data_len = spec.g1_data.max(spec.g2_data);
    let mut out =
        Vec::with_capacity(data.len() + (spec.g1_blocks + spec.g2_blocks) * spec.ec_per_block);
    for i in 0..max_data_len {
        for block in &data_blocks {
            if i < block.len() {
                out.push(block[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for block in &ec_blocks {
            out.push(block[i]);
        }
    }
    out
}

fn set_fn(size: usize, modules: &mut [bool], is_fn: &mut [bool], x: usize, y: usize, dark: bool) {
    modules[y * size + x] = dark;
    is_fn[y * size + x] = true;
}

fn draw_finder(size: usize, modules: &mut [bool], is_fn: &mut [bool], cx: isize, cy: isize) {
    for dy in -4..=4isize {
        for dx in -4..=4isize {
            let x = cx + dx;
            let y = cy + dy;
            if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
                let dist = dx.abs().max(dy.abs());
                let dark = dist != 2 && dist != 4;
                set_fn(size, modules, is_fn, x as usize, y as usize, dark);
            }
        }
    }
}

fn draw_alignment(size: usize, modules: &mut [bool], is_fn: &mut [bool], cx: usize, cy: usize) {
    for dy in -2..=2isize {
        for dx in -2..=2isize {
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 1;
            let x = (cx as isize + dx) as usize;
            let y = (cy as isize + dy) as usize;
            set_fn(size, modules, is_fn, x, y, dark);
        }
    }
}

fn alignment_centers(version: u8, size: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let num = usize::from(version / 7) + 2;
    let step = if version == 32 {
        26
    } else {
        ((size - 13) * 2 + (num - 1)) / ((num - 1) * 2) * 2
    };
    let mut pos = vec![6usize];
    let mut cur = size - 7;
    while pos.len() < num {
        pos.push(cur);
        cur = cur.saturating_sub(step);
    }
    pos[1..].reverse();
    pos
}

fn draw_function_patterns(version: u8, size: usize, modules: &mut [bool], is_fn: &mut [bool]) {
    // Timing patterns
    for i in 0..size {
        set_fn(size, modules, is_fn, 6, i, i % 2 == 0);
        set_fn(size, modules, is_fn, i, 6, i % 2 == 0);
    }

    // Finder patterns + separators
    draw_finder(size, modules, is_fn, 3, 3);
    draw_finder(size, modules, is_fn, (size - 4) as isize, 3);
    draw_finder(size, modules, is_fn, 3, (size - 4) as isize);

    // Alignment patterns
    let centers = alignment_centers(version, size);
    let n = centers.len();
    for (i, &cy) in centers.iter().enumerate() {
        for (j, &cx) in centers.iter().enumerate() {
            if (i == 0 && j == 0) || (i == 0 && j + 1 == n) || (i + 1 == n && j == 0) {
                continue;
            }
            draw_alignment(size, modules, is_fn, cx, cy);
        }
    }

    // Reserve format information areas (will be overwritten per mask)
    for i in 0..=8 {
        if i != 6 {
            set_fn(size, modules, is_fn, 8, i, false);
            set_fn(size, modules, is_fn, i, 8, false);
        }
    }
    for i in 0..8 {
        set_fn(size, modules, is_fn, size - 1 - i, 8, false);
        set_fn(size, modules, is_fn, 8, size - 1 - i, false);
    }
    // Dark module
    set_fn(size, modules, is_fn, 8, size - 8, true);

    // Version information (versions >= 7)
    if version >= 7 {
        let mut rem = u32::from(version);
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
        }
        let bits = (u32::from(version) << 12) | rem;
        for i in 0..18 {
            let dark = ((bits >> i) & 1) != 0;
            let a = size - 11 + (i % 3);
            let b = i / 3;
            set_fn(size, modules, is_fn, a, b, dark);
            set_fn(size, modules, is_fn, b, a, dark);
        }
    }
}

fn draw_format_bits(size: usize, mask: u8, modules: &mut [bool]) {
    // ECC Level L format indicator = 01
    let data = (0b01u32 << 3) | u32::from(mask & 0b111);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    // First copy (around top-left finder)
    for i in 0..6 {
        modules[i * size + 8] = ((bits >> i) & 1) != 0;
    }
    modules[7 * size + 8] = ((bits >> 6) & 1) != 0;
    modules[8 * size + 8] = ((bits >> 7) & 1) != 0;
    modules[8 * size + 7] = ((bits >> 8) & 1) != 0;
    for i in 9..15 {
        modules[8 * size + (14 - i)] = ((bits >> i) & 1) != 0;
    }

    // Second copy (split between top-right and bottom-left)
    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = ((bits >> i) & 1) != 0;
    }
    for i in 8..15 {
        modules[(size - 15 + i) * size + 8] = ((bits >> i) & 1) != 0;
    }
    modules[(size - 8) * size + 8] = true;
}

fn draw_codewords(size: usize, data: &[u8], modules: &mut [bool], is_fn: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = data.len() * 8;
    let mut right = (size - 1) as isize;
    let mut upward = true;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for vert in 0..size {
            let y = if upward { size - 1 - vert } else { vert };
            for j in 0..2 {
                let x = (right - j) as usize;
                if !is_fn[y * size + x] {
                    let dark = if bit_idx < total_bits {
                        ((data[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0
                    } else {
                        false
                    };
                    modules[y * size + x] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(size: usize, mask: u8, modules: &mut [bool], is_fn: &[bool]) {
    for y in 0..size {
        for x in 0..size {
            if is_fn[y * size + x] {
                continue;
            }
            let invert = match mask {
                0 => (x + y) % 2 == 0,
                1 => y % 2 == 0,
                2 => x % 3 == 0,
                3 => (x + y) % 3 == 0,
                4 => (x / 3 + y / 2) % 2 == 0,
                5 => (x * y) % 2 + (x * y) % 3 == 0,
                6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
                7 => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
                _ => false,
            };
            if invert {
                modules[y * size + x] = !modules[y * size + x];
            }
        }
    }
}

fn compute_penalty(size: usize, modules: &[bool]) -> u64 {
    let mut penalty = 0u64;
    // Rule 1: adjacent runs of 5+ same-color modules in rows & columns
    for y in 0..size {
        let mut run_color = modules[y * size];
        let mut run_len = 1u64;
        for x in 1..size {
            let c = modules[y * size + x];
            if c == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = c;
                run_len = 1;
            }
        }
    }
    for x in 0..size {
        let mut run_color = modules[x];
        let mut run_len = 1u64;
        for y in 1..size {
            let c = modules[y * size + x];
            if c == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = c;
                run_len = 1;
            }
        }
    }
    // Rule 2: 2x2 blocks of same color
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = modules[y * size + x];
            if c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                penalty += 3;
            }
        }
    }
    // Rule 4: balance of dark modules
    let dark = modules.iter().filter(|&&m| m).count();
    let total = modules.len();
    let k = ((dark as isize * 20 - total as isize * 10).unsigned_abs()) / total;
    penalty += (k as u64) * 10;
    penalty
}
