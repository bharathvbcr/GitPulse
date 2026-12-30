// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GPUI `View` and `Element` for the Stage 1 standalone terminal pane.
//!
//! Wires:
//! - Custom `TerminalGridElement` implementing `gpui::Element` with cell painting,
//!   wide-glyph rendering, selection & find-match highlighting, cursor painting,
//!   and baseline AccessKit accessibility (`a11y_role` / `write_a11y_info`).
//! - Manual `gpui::EntityInputHandler` on `TerminalPaneView` for OS IME composition
//!   (preedit marking, range replacement, commit forwarding to PTY).
//! - Wheel/trackpad scrollback navigation with bottom-pin guard and in-pane Find Bar.

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::ops::Range;
use std::panic::Location;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::{Duration, Instant};

use gpui::accesskit::{Node as A11yNode, Role as A11yRole};
use gpui::{
    div, fill, font, hsla, point, px, rgb, size, App, Bounds, Context, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, Font, FontFallbacks,
    FontFeatures, FontId, FontStyle, FontWeight, GlobalElementId, Hsla, InspectorElementId,
    InteractiveElement, IntoElement, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, Rgba, ScrollDelta,
    ScrollEvent, ShapedLine, SharedString, StrikethroughStyle, Style, Styled, Task, TextAlign,
    TextRun, TextSystem, UTF16Selection, UnderlineStyle, Window, WindowTextSystem,
};

use crate::terminal::{
    CachedViewportSnapshot, CellStyle, GridPoint, HighlightKind, RgbColor, SelectionRange,
    StyledCell, TerminalPaneState, DEFAULT_BG, DEFAULT_FG, SEARCH_HIGHLIGHT_LIMIT,
};

/// Callback invoked whenever the GPUI view emits bytes to write to the PTY
/// (typed input, committed IME text, or terminal query replies).
pub type PtyWriteCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Callback invoked whenever the terminal viewport grid dimensions change
/// and need to be forwarded to `waylode-ptyd`.
pub type PtyResizeCallback = Arc<dyn Fn(u16, u16) + Send + Sync>;

/// Default debounce window (milliseconds) for forwarding rapid window-drag
/// resize events to `waylode-ptyd`.
pub const PTY_RESIZE_DEBOUNCE_MS: u64 = 50;

/// Default monospace font family for Stage 1 terminal rendering.
#[cfg(target_os = "macos")]
pub const DEFAULT_TERMINAL_FONT_FAMILY: &str = "SF Mono";
/// Default monospace font family for Stage 1 terminal rendering.
#[cfg(target_os = "windows")]
pub const DEFAULT_TERMINAL_FONT_FAMILY: &str = "Cascadia Mono";
/// Default monospace font family for Stage 1 terminal rendering.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const DEFAULT_TERMINAL_FONT_FAMILY: &str = "DejaVu Sans Mono";

/// Default monospace font size in logical pixels.
pub const DEFAULT_TERMINAL_FONT_SIZE_PX: f32 = 13.0;
/// Minimum supported monospace font size in logical pixels.
pub const MIN_TERMINAL_FONT_SIZE_PX: f32 = 6.0;
/// Maximum supported monospace font size in logical pixels.
pub const MAX_TERMINAL_FONT_SIZE_PX: f32 = 72.0;

/// Default maximum number of cached `(grapheme, style, metrics)` shaped cells.
pub const DEFAULT_SHAPED_CELL_CACHE_CAPACITY: usize = 4_096;

/// Default maximum number of cached full-row [`ShapedRow`] buffers.
pub const DEFAULT_SHAPED_ROW_CACHE_CAPACITY: usize = 512;

/// Explicit monospace typography configuration for [`TerminalPaneView`].
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalFontConfig {
    pub family: SharedString,
    pub font_size_px: f32,
    /// Opt-in OpenType programming ligatures (`calt` + `liga`). Defaults to `false`.
    pub ligatures: bool,
}

impl Default for TerminalFontConfig {
    fn default() -> Self {
        Self {
            family: SharedString::from(DEFAULT_TERMINAL_FONT_FAMILY),
            font_size_px: DEFAULT_TERMINAL_FONT_SIZE_PX,
            ligatures: false,
        }
    }
}

impl TerminalFontConfig {
    /// Creates a new monospace font configuration, clamping non-finite or out-of-range
    /// sizes to `[MIN_TERMINAL_FONT_SIZE_PX, MAX_TERMINAL_FONT_SIZE_PX]`.
    pub fn new(family: impl Into<SharedString>, font_size_px: f32) -> Self {
        let family = family.into();
        let family = if family.trim().is_empty() {
            SharedString::from(DEFAULT_TERMINAL_FONT_FAMILY)
        } else {
            family
        };
        let font_size_px = if font_size_px.is_finite() {
            font_size_px.clamp(MIN_TERMINAL_FONT_SIZE_PX, MAX_TERMINAL_FONT_SIZE_PX)
        } else {
            DEFAULT_TERMINAL_FONT_SIZE_PX
        };
        Self {
            family,
            font_size_px,
            ligatures: false,
        }
    }

    /// Enables or disables opt-in OpenType programming ligatures (`calt` + `liga`).
    pub fn with_ligatures(mut self, enabled: bool) -> Self {
        self.ligatures = enabled;
        self
    }

    /// Builds a GPUI [`Font`] with explicit monospace family and cross-platform monospace fallbacks.
    pub fn to_gpui_font(&self) -> Font {
        const MONOSPACE_FALLBACKS: &[&str] = &[
            "SF Mono",
            "Menlo",
            "Monaco",
            "Cascadia Mono",
            "Consolas",
            "JetBrains Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Noto Sans Mono",
            "monospace",
        ];
        let fallbacks: Vec<String> = MONOSPACE_FALLBACKS
            .iter()
            .copied()
            .filter(|name| *name != self.family.as_ref())
            .map(str::to_owned)
            .collect();
        let mut gpui_font = font(self.family.clone());
        gpui_font.fallbacks = Some(FontFallbacks::from_fonts(fallbacks));
        gpui_font.features = font_features_for_ligatures(self.ligatures);
        gpui_font
    }
}

/// Returns OpenType [`FontFeatures`] enabling `calt` and `liga` when `ligatures` is `true`,
/// or explicitly disabling ligatures when `false`.
pub fn font_features_for_ligatures(ligatures: bool) -> FontFeatures {
    if ligatures {
        FontFeatures(Arc::new(vec![("calt".into(), 1), ("liga".into(), 1)]))
    } else {
        FontFeatures::disable_ligatures()
    }
}

/// Measured floating-point monospace cell metrics for a specific `(font_id, font_size, scale_factor)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeasuredCellMetrics {
    pub font_id: FontId,
    pub font_size_px: f32,
    pub scale_factor: f32,
    pub cell_width_px: f32,
    pub cell_height_px: f32,
}

fn finalize_cell_metrics(
    font_id: FontId,
    font_size_px: f32,
    scale_factor: f32,
    raw_width_px: f32,
    raw_ascent_px: f32,
    raw_descent_px: f32,
) -> MeasuredCellMetrics {
    let font_size_px = if font_size_px.is_finite() && font_size_px > 0.0 {
        font_size_px
    } else {
        DEFAULT_TERMINAL_FONT_SIZE_PX
    };
    let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let cell_width_px = if raw_width_px.is_finite() && raw_width_px > 0.0 {
        raw_width_px.max(1.0)
    } else {
        (font_size_px * 0.6).max(1.0)
    };
    let natural_height = raw_ascent_px.abs() + raw_descent_px.abs();
    let cell_height_px = if natural_height.is_finite() && natural_height > 0.0 {
        natural_height.max(font_size_px * 1.2).max(1.0)
    } else {
        (font_size_px * 1.25).max(1.0)
    };
    MeasuredCellMetrics {
        font_id,
        font_size_px,
        scale_factor,
        cell_width_px,
        cell_height_px,
    }
}

/// Measures floating-point monospace cell width and line height from GPUI's [`WindowTextSystem`].
pub fn measure_monospace_cell_metrics(
    text_system: &WindowTextSystem,
    base_font: &Font,
    font_size: Pixels,
    scale_factor: f32,
) -> MeasuredCellMetrics {
    let font_id = text_system.resolve_font(base_font);
    let raw_width_px = f32::from(text_system.layout_width(font_id, font_size, '0'));
    let raw_ascent_px = f32::from(text_system.ascent(font_id, font_size));
    let raw_descent_px = f32::from(text_system.descent(font_id, font_size));
    finalize_cell_metrics(
        font_id,
        f32::from(font_size),
        scale_factor,
        raw_width_px,
        raw_ascent_px,
        raw_descent_px,
    )
}

/// Measures floating-point monospace cell width and line height directly from a GPUI [`TextSystem`]
/// (used by headless verification tests and Stage 1 shaping benchmarks).
pub fn measure_monospace_cell_metrics_from_text_system(
    text_system: &TextSystem,
    base_font: &Font,
    font_size: Pixels,
    scale_factor: f32,
) -> MeasuredCellMetrics {
    let font_id = text_system.resolve_font(base_font);
    let raw_width_px = text_system
        .advance(font_id, font_size, '0')
        .map(|s| f32::from(s.width))
        .unwrap_or_else(|_| f32::from(text_system.layout_width(font_id, font_size, '0')));
    let raw_ascent_px = f32::from(text_system.ascent(font_id, font_size));
    let raw_descent_px = f32::from(text_system.descent(font_id, font_size));
    finalize_cell_metrics(
        font_id,
        f32::from(font_size),
        scale_factor,
        raw_width_px,
        raw_ascent_px,
        raw_descent_px,
    )
}

/// Builds the GPUI [`TextRun`] for a terminal cell or contiguous ligature run.
pub fn build_cell_text_run(base_font: &Font, style: CellStyle, byte_len: usize) -> TextRun {
    let ligatures = base_font.features.is_calt_enabled().unwrap_or(false);
    build_cell_text_run_with_ligatures(base_font, style, byte_len, ligatures)
}

/// Builds a GPUI [`TextRun`] with explicit OpenType `calt`/`liga` feature control.
pub fn build_cell_text_run_with_ligatures(
    base_font: &Font,
    style: CellStyle,
    byte_len: usize,
    ligatures: bool,
) -> TextRun {
    let fg = rgb_to_hsla(style.fg);
    let mut run_font = base_font.clone();
    if style.bold {
        run_font.weight = FontWeight::BOLD;
    }
    if style.italic {
        run_font.style = FontStyle::Italic;
    }
    run_font.features = font_features_for_ligatures(ligatures);
    let underline = style.underline.then_some(UnderlineStyle {
        thickness: px(1.0),
        color: Some(fg),
        wavy: style.undercurl,
    });
    let strikethrough = style.strikeout.then_some(StrikethroughStyle {
        thickness: px(1.0),
        color: Some(fg),
    });
    TextRun {
        len: byte_len,
        font: run_font,
        color: fg,
        background_color: None,
        underline,
        strikethrough,
    }
}

/// A column-anchored text run ready to pass to `WindowTextSystem::shape_line`.
///
/// When `ligatures` is disabled, every cell becomes its own 1-cell run (fast per-cell
/// `ShapedCellCache` path). When `ligatures` is enabled, contiguous single-column ASCII
/// cells sharing a [`CellStyle`] are coalesced into a multi-cell run so OpenType `calt`
/// and `liga` can form programming ligatures (`=>`, `!=`, `->`, `===`) while wide emoji,
/// CJK, combining marks, spaces, and style changes remain locked to exact `cell_origin`
/// columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapedCellRun {
    pub start_col: usize,
    pub col_len: usize,
    pub text: String,
    pub style: CellStyle,
    pub is_wide: bool,
}

fn is_ligature_run_eligible(cell: &StyledCell) -> bool {
    !cell.is_wide && cell.text.len() == 1 && cell.text.is_ascii()
}

/// Groups a row's [`StyledCell`] entries into column-anchored [`ShapedCellRun`]s.
pub fn group_row_shaping_runs(cells: &[StyledCell], ligatures: bool) -> Vec<ShapedCellRun> {
    if cells.is_empty() {
        return Vec::new();
    }
    if !ligatures {
        return cells
            .iter()
            .map(|cell| ShapedCellRun {
                start_col: cell.col,
                col_len: if cell.is_wide { 2 } else { 1 },
                text: cell.text.clone(),
                style: cell.style,
                is_wide: cell.is_wide,
            })
            .collect();
    }

    let mut runs: Vec<ShapedCellRun> = Vec::with_capacity(cells.len());
    for cell in cells {
        let eligible = is_ligature_run_eligible(cell);
        if eligible {
            if let Some(last) = runs.last_mut() {
                if !last.is_wide
                    && last.text.is_ascii()
                    && last.style == cell.style
                    && last.start_col + last.col_len == cell.col
                {
                    last.text.push_str(&cell.text);
                    last.col_len += 1;
                    continue;
                }
            }
        }
        runs.push(ShapedCellRun {
            start_col: cell.col,
            col_len: if cell.is_wide { 2 } else { 1 },
            text: cell.text.clone(),
            style: cell.style,
            is_wide: cell.is_wide,
        });
    }
    runs
}

/// Computes the exact pixel origin `(bounds.x + col * cell_w, bounds.y + row * cell_h)`
/// for a cell at `(col, row)`.
#[inline]
pub fn cell_origin(
    bounds_origin: Point<Pixels>,
    col: usize,
    row: usize,
    cell_w: f32,
    cell_h: f32,
) -> Point<Pixels> {
    point(
        bounds_origin.x + px(col as f32 * cell_w),
        bounds_origin.y + px(row as f32 * cell_h),
    )
}

/// Computes the exact pixel bounding box for a single terminal cell at `(col, row)`.
#[inline]
pub fn cell_bounds(
    bounds_origin: Point<Pixels>,
    col: usize,
    row: usize,
    cell_w: f32,
    cell_h: f32,
) -> Bounds<Pixels> {
    Bounds::new(
        cell_origin(bounds_origin, col, row, cell_w, cell_h),
        size(px(cell_w), px(cell_h)),
    )
}

/// Converts a viewport-relative pixel offset `(rel_x, rel_y)` into a clamped 0-based `(row, col)`.
#[inline]
pub fn pixel_offset_to_cell(
    rel_x: f32,
    rel_y: f32,
    cell_w: f32,
    cell_h: f32,
    rows: usize,
    cols: usize,
) -> (usize, usize) {
    let safe_w = cell_w.max(1.0);
    let safe_h = cell_h.max(1.0);
    let col = ((rel_x.max(0.0) / safe_w).floor() as usize).min(cols.saturating_sub(1));
    let row = ((rel_y.max(0.0) / safe_h).floor() as usize).min(rows.saturating_sub(1));
    (row, col)
}

/// Cache key for a shaped terminal cell or run:
/// `(grapheme_or_run_text, CellStyle, font_id, font_size, scale_factor, ligatures)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShapedCellKey {
    pub text: SharedString,
    pub style: CellStyle,
    pub font_id: FontId,
    pub font_size_bits: u32,
    pub scale_factor_bits: u32,
    pub ligatures: bool,
}

impl ShapedCellKey {
    pub fn new(
        text: impl Into<SharedString>,
        style: CellStyle,
        font_id: FontId,
        font_size_px: f32,
        scale_factor: f32,
    ) -> Self {
        Self::with_ligatures(text, style, font_id, font_size_px, scale_factor, false)
    }

    pub fn with_ligatures(
        text: impl Into<SharedString>,
        style: CellStyle,
        font_id: FontId,
        font_size_px: f32,
        scale_factor: f32,
        ligatures: bool,
    ) -> Self {
        Self {
            text: text.into(),
            style,
            font_id,
            font_size_bits: font_size_px.to_bits(),
            scale_factor_bits: scale_factor.to_bits(),
            ligatures,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShapedCellMetricsKey {
    font_id: FontId,
    font_size_bits: u32,
    scale_factor_bits: u32,
}

/// Diagnostic counters for [`BoundedCellCache`] / [`ShapedCellCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShapedCellCacheStats {
    pub entries: usize,
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub invalidations: u64,
}

impl ShapedCellCacheStats {
    /// Returns the cache hit rate in `0.0..=1.0`, or `0.0` when no lookups have occurred.
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }
}

/// Bounded per-cell glyph cache with O(1) amortized clock/second-chance eviction
/// and automatic invalidation when font ID, font size, or DPI scale factor changes.
pub struct BoundedCellCache<V> {
    capacity: usize,
    active_metrics: Option<ShapedCellMetricsKey>,
    entries: HashMap<ShapedCellKey, (V, bool)>,
    order: VecDeque<ShapedCellKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
    invalidations: u64,
}

impl<V> BoundedCellCache<V> {
    /// Creates a bounded cell cache with `capacity.max(1)` maximum entries.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            capacity,
            active_metrics: None,
            entries: HashMap::with_capacity(capacity.min(1024)),
            order: VecDeque::with_capacity(capacity.min(1024)),
            hits: 0,
            misses: 0,
            evictions: 0,
            invalidations: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> ShapedCellCacheStats {
        ShapedCellCacheStats {
            entries: self.entries.len(),
            capacity: self.capacity,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            invalidations: self.invalidations,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    /// Synchronizes the cache with the active `(font_id, font_size_px, scale_factor)`.
    ///
    /// Clears all cached entries and increments `invalidations` whenever the active
    /// font, font size, or DPI scale factor changes from a previously recorded value.
    pub fn sync_metrics(&mut self, font_id: FontId, font_size_px: f32, scale_factor: f32) -> bool {
        let next = ShapedCellMetricsKey {
            font_id,
            font_size_bits: font_size_px.to_bits(),
            scale_factor_bits: scale_factor.to_bits(),
        };
        match self.active_metrics {
            Some(prev) if prev == next => false,
            Some(_) => {
                self.clear();
                self.active_metrics = Some(next);
                self.invalidations += 1;
                true
            }
            None => {
                self.active_metrics = Some(next);
                false
            }
        }
    }

    /// Returns a cached value for `key`, or computes and inserts it using `build`,
    /// evicting one cold entry via second-chance clock eviction if at capacity.
    pub fn get_or_insert_with<F>(&mut self, key: ShapedCellKey, build: F) -> &V
    where
        F: FnOnce() -> V,
    {
        if self.entries.contains_key(&key) {
            self.hits += 1;
            let entry = self
                .entries
                .get_mut(&key)
                .expect("verified key exists in cache");
            entry.1 = true;
            return &entry.0;
        }

        self.misses += 1;
        if self.entries.len() >= self.capacity {
            self.evict_one();
        }
        let val = build();
        self.order.push_back(key.clone());
        self.entries.insert(key.clone(), (val, true));
        &self.entries[&key].0
    }

    fn evict_one(&mut self) {
        while let Some(candidate) = self.order.pop_front() {
            let should_evict = match self.entries.get_mut(&candidate) {
                Some((_, used)) if *used => {
                    *used = false;
                    false
                }
                Some(_) => true,
                None => continue,
            };
            if should_evict {
                self.entries.remove(&candidate);
                self.evictions += 1;
                return;
            } else {
                self.order.push_back(candidate);
            }
        }
    }
}

/// Bounded cache of GPUI [`ShapedLine`] instances keyed by `(grapheme_text, CellStyle, font_id, font_size, scale_factor)`.
pub type ShapedCellCache = BoundedCellCache<ShapedLine>;

/// Cache key for a full-row shaped buffer:
/// `(row_content_and_style_hash, font_id, font_size, scale_factor, ligatures)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapedRowKey {
    pub content_hash: u64,
    pub font_id: FontId,
    pub font_size_bits: u32,
    pub scale_factor_bits: u32,
    pub ligatures: bool,
}

impl ShapedRowKey {
    #[inline]
    pub fn new(
        content_hash: u64,
        font_id: FontId,
        font_size_px: f32,
        scale_factor: f32,
        ligatures: bool,
    ) -> Self {
        Self {
            content_hash,
            font_id,
            font_size_bits: font_size_px.to_bits(),
            scale_factor_bits: scale_factor.to_bits(),
            ligatures,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShapedRowMetricsKey {
    font_id: FontId,
    font_size_bits: u32,
    scale_factor_bits: u32,
    ligatures: bool,
}

/// Bounded row-level cache with O(1) amortized second-chance clock eviction,
/// single-lookup hits, and automatic invalidation on font, size, DPI, or ligature changes.
pub struct BoundedRowCache<V> {
    capacity: usize,
    active_metrics: Option<ShapedRowMetricsKey>,
    entries: HashMap<ShapedRowKey, (V, bool)>,
    order: VecDeque<ShapedRowKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
    invalidations: u64,
}

impl<V> BoundedRowCache<V> {
    /// Creates a bounded row cache with `capacity.max(1)` maximum entries.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            capacity,
            active_metrics: None,
            entries: HashMap::with_capacity(capacity.min(512)),
            order: VecDeque::with_capacity(capacity.min(512)),
            hits: 0,
            misses: 0,
            evictions: 0,
            invalidations: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> ShapedCellCacheStats {
        ShapedCellCacheStats {
            entries: self.entries.len(),
            capacity: self.capacity,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            invalidations: self.invalidations,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    /// Synchronizes the cache with the active `(font_id, font_size_px, scale_factor, ligatures)`.
    ///
    /// Clears all cached entries and increments `invalidations` whenever any of those
    /// parameters change from a previously recorded value.
    pub fn sync_metrics(
        &mut self,
        font_id: FontId,
        font_size_px: f32,
        scale_factor: f32,
        ligatures: bool,
    ) -> bool {
        let next = ShapedRowMetricsKey {
            font_id,
            font_size_bits: font_size_px.to_bits(),
            scale_factor_bits: scale_factor.to_bits(),
            ligatures,
        };
        match self.active_metrics {
            Some(prev) if prev == next => false,
            Some(_) => {
                self.clear();
                self.active_metrics = Some(next);
                self.invalidations += 1;
                true
            }
            None => {
                self.active_metrics = Some(next);
                false
            }
        }
    }

    /// Returns a cached value for `key` with a single hash lookup on hits when below capacity,
    /// or computes and inserts it via `build`, evicting one cold entry if at capacity.
    pub fn get_or_insert_with<F>(&mut self, key: ShapedRowKey, build: F) -> &V
    where
        F: FnOnce() -> V,
    {
        if self.entries.len() < self.capacity {
            return match self.entries.entry(key) {
                Entry::Occupied(occ) => {
                    self.hits += 1;
                    let entry = occ.into_mut();
                    entry.1 = true;
                    &entry.0
                }
                Entry::Vacant(vac) => {
                    self.misses += 1;
                    let val = build();
                    self.order.push_back(key);
                    &vac.insert((val, true)).0
                }
            };
        }

        if self.entries.contains_key(&key) {
            self.hits += 1;
            let entry = self
                .entries
                .get_mut(&key)
                .expect("verified row key exists in cache");
            entry.1 = true;
            return &entry.0;
        }

        self.misses += 1;
        self.evict_one();
        let val = build();
        self.order.push_back(key);
        match self.entries.entry(key) {
            Entry::Occupied(occ) => {
                let entry = occ.into_mut();
                *entry = (val, true);
                &entry.0
            }
            Entry::Vacant(vac) => &vac.insert((val, true)).0,
        }
    }

    fn evict_one(&mut self) {
        while let Some(candidate) = self.order.pop_front() {
            let should_evict = match self.entries.get_mut(&candidate) {
                Some((_, used)) if *used => {
                    *used = false;
                    false
                }
                Some(_) => true,
                None => continue,
            };
            if should_evict {
                self.entries.remove(&candidate);
                self.evictions += 1;
                return;
            } else {
                self.order.push_back(candidate);
            }
        }
    }
}

/// Column-anchored [`ShapedLine`] segment belonging to a [`ShapedRow`].
///
/// Pure-ASCII rows contain exactly one segment covering the entire row (1 `ShapedLine::paint()`
/// call). Rows containing wide CJK, ZWJ emoji, combining marks, or non-ASCII fallback glyphs
/// split at non-ASCII column anchors so subsequent ASCII columns remain locked to exact
/// `cell_origin()` coordinates.
#[derive(Clone, Debug)]
pub struct AnchoredShapedSegment {
    pub start_col: usize,
    pub col_len: usize,
    pub shaped: ShapedLine,
}

/// Cached shaped representation of a single visible terminal row.
#[derive(Clone, Debug, Default)]
pub struct ShapedRow {
    pub segments: Vec<AnchoredShapedSegment>,
}

impl ShapedRow {
    /// Number of `ShapedLine::paint()` calls required to render this row.
    #[inline]
    pub fn paint_call_count(&self) -> usize {
        self.segments.len()
    }
}

/// Bounded cache of full-row [`ShapedRow`] buffers keyed by [`ShapedRowKey`].
pub type ShapedRowCache = BoundedRowCache<ShapedRow>;

/// Pre-shaping plan for one column-anchored segment of a terminal row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapedRowSegmentSpec {
    pub start_col: usize,
    pub col_len: usize,
    pub text: String,
    /// Contiguous `(byte_len, CellStyle)` spans summing to `text.len()`.
    pub runs: Vec<(usize, CellStyle)>,
    pub is_ascii_only: bool,
}

const PLAIN_SPACE_STYLE: CellStyle = CellStyle {
    fg: DEFAULT_FG,
    bold: false,
    italic: false,
    dim: false,
    underline: false,
    undercurl: false,
    strikeout: false,
};

#[inline]
fn is_plain_ascii_cell(cell: &StyledCell) -> bool {
    !cell.is_wide && cell.text.len() == 1 && cell.text.is_ascii()
}

#[inline]
fn style_can_absorb_blank_spaces(style: CellStyle) -> bool {
    !style.underline && !style.undercurl && !style.strikeout && !style.bold && !style.italic
}

/// Plans how a terminal row's occupied [`StyledCell`]s are packed into multi-run
/// [`ShapedRowSegmentSpec`] segments.
///
/// - A pure-ASCII row (even with many ANSI color/style transitions and interior spaces)
///   produces **1 segment** covering the entire row.
/// - Any wide CJK, ZWJ emoji, combining-mark, or non-ASCII fallback cell is isolated at its
///   exact `cell.col` anchor so proportional fallback advances cannot drift subsequent ASCII
///   columns out of alignment with selection, search, or cursor quads.
pub fn build_row_shaping_plan(cells: &[StyledCell]) -> Vec<ShapedRowSegmentSpec> {
    if cells.is_empty() {
        return Vec::new();
    }

    let mut segments: Vec<ShapedRowSegmentSpec> = Vec::with_capacity(1);
    let mut cur_ascii: Option<ShapedRowSegmentSpec> = None;

    for cell in cells {
        if is_plain_ascii_cell(cell) {
            match cur_ascii.as_mut() {
                Some(seg) => {
                    let expected_col = seg.start_col + seg.col_len;
                    if cell.col > expected_col {
                        let gap = cell.col - expected_col;
                        for _ in 0..gap {
                            seg.text.push(' ');
                        }
                        if let Some(last_run) = seg.runs.last_mut() {
                            if style_can_absorb_blank_spaces(last_run.1) {
                                last_run.0 += gap;
                            } else {
                                seg.runs.push((gap, PLAIN_SPACE_STYLE));
                            }
                        } else {
                            seg.runs.push((gap, PLAIN_SPACE_STYLE));
                        }
                        seg.col_len += gap;
                    }
                    seg.text.push_str(&cell.text);
                    seg.col_len += 1;
                    if let Some(last_run) = seg.runs.last_mut() {
                        if last_run.1 == cell.style {
                            last_run.0 += cell.text.len();
                        } else {
                            seg.runs.push((cell.text.len(), cell.style));
                        }
                    } else {
                        seg.runs.push((cell.text.len(), cell.style));
                    }
                }
                None => {
                    let mut text = String::with_capacity(32);
                    text.push_str(&cell.text);
                    cur_ascii = Some(ShapedRowSegmentSpec {
                        start_col: cell.col,
                        col_len: 1,
                        text,
                        runs: vec![(cell.text.len(), cell.style)],
                        is_ascii_only: true,
                    });
                }
            }
        } else {
            if let Some(seg) = cur_ascii.take() {
                segments.push(seg);
            }
            segments.push(ShapedRowSegmentSpec {
                start_col: cell.col,
                col_len: if cell.is_wide { 2 } else { 1 },
                text: cell.text.clone(),
                runs: vec![(cell.text.len(), cell.style)],
                is_ascii_only: false,
            });
        }
    }

    if let Some(seg) = cur_ascii.take() {
        segments.push(seg);
    }

    segments
}

/// Shapes a visible terminal row into a cached [`ShapedRow`] using GPUI's [`WindowTextSystem`].
///
/// - Pure-ASCII rows invoke `WindowTextSystem::shape_line()` **once** with contiguous
///   `Vec<TextRun>` spans and `FontFeatures::disable_ligatures()` when `ligatures` is `false`.
/// - Rows with wide CJK, ZWJ emoji, combining marks, or non-ASCII fallback glyphs split at
///   non-ASCII column anchors.
/// - As an additional column-alignment safeguard, if a multi-column ASCII segment's shaped
///   advance drifts from `col_len * cell_w` beyond tolerance, it falls back to column-anchored
///   per-cell shaping so selection and cursor quads never misalign.
pub fn shape_terminal_row(
    text_system: &WindowTextSystem,
    base_font: &Font,
    font_size: Pixels,
    cell_w: f32,
    cells: &[StyledCell],
    ligatures: bool,
) -> ShapedRow {
    let plan = build_row_shaping_plan(cells);
    if plan.is_empty() {
        return ShapedRow::default();
    }

    let mut segments = Vec::with_capacity(plan.len());
    let drift_tolerance = (cell_w * 0.45).max(1.0);

    for spec in plan {
        let seg_ligatures = ligatures && spec.is_ascii_only && spec.col_len > 1;
        let text_runs: Vec<TextRun> = spec
            .runs
            .iter()
            .map(|&(byte_len, style)| {
                build_cell_text_run_with_ligatures(base_font, style, byte_len, seg_ligatures)
            })
            .collect();
        let shaped = text_system.shape_line(
            SharedString::from(spec.text.clone()),
            font_size,
            &text_runs,
            None,
        );

        // Column-alignment safeguard: verify multi-column ASCII advance stays locked to `cell_w`.
        let expected_w = spec.col_len as f32 * cell_w;
        let drifted = spec.is_ascii_only
            && spec.col_len > 1
            && cell_w.is_finite()
            && cell_w > 0.0
            && (f32::from(shaped.width()) - expected_w).abs() > drift_tolerance;

        if drifted {
            let mut byte_offset = 0usize;
            for (run_len, style) in &spec.runs {
                let slice = &spec.text[byte_offset..byte_offset + *run_len];
                for (i, ch) in slice.char_indices() {
                    if ch != ' ' || style.underline || style.strikeout {
                        let col = spec.start_col + byte_offset + i;
                        let mut ch_buf = [0u8; 4];
                        let ch_str = ch.encode_utf8(&mut ch_buf);
                        let run = build_cell_text_run_with_ligatures(
                            base_font,
                            *style,
                            ch_str.len(),
                            false,
                        );
                        let cell_shaped = text_system.shape_line(
                            SharedString::from(ch_str.to_owned()),
                            font_size,
                            &[run],
                            None,
                        );
                        segments.push(AnchoredShapedSegment {
                            start_col: col,
                            col_len: 1,
                            shaped: cell_shaped,
                        });
                    }
                }
                byte_offset += *run_len;
            }
        } else {
            segments.push(AnchoredShapedSegment {
                start_col: spec.start_col,
                col_len: spec.col_len,
                shaped,
            });
        }
    }

    ShapedRow { segments }
}

/// Converts viewport pixel bounds and measured floating-point cell metrics into `(rows, cols)`.
///
/// Returns `None` when bounds or cell metrics are non-positive, non-finite, or smaller than
/// one cell (preventing spurious 0x0 or 1x1 resizes before initial layout settles).
pub fn bounds_to_grid_size(
    width_px: f32,
    height_px: f32,
    cell_width_px: f32,
    cell_height_px: f32,
) -> Option<(usize, usize)> {
    if !width_px.is_finite()
        || !height_px.is_finite()
        || !cell_width_px.is_finite()
        || !cell_height_px.is_finite()
        || width_px <= 0.0
        || height_px <= 0.0
        || cell_width_px <= 0.0
        || cell_height_px <= 0.0
    {
        return None;
    }
    let cols = ((width_px as f64 / cell_width_px as f64) + 1e-5).floor() as usize;
    let rows = ((height_px as f64 / cell_height_px as f64) + 1e-5).floor() as usize;
    if rows == 0 || cols == 0 {
        return None;
    }
    Some((rows.min(u16::MAX as usize), cols.min(u16::MAX as usize)))
}

/// Decision returned by [`ResizeController::on_bounds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeDecision {
    /// True when `(rows, cols)` changed and `TerminalPaneState::resize` must run.
    pub resize_grid: bool,
    /// `Some((rows, cols))` when the PTY resize callback should be invoked immediately.
    pub notify_pty: Option<(u16, u16)>,
    /// True when a newer size is buffered inside the debounce window and needs a trailing flush.
    pub schedule_flush: bool,
}

/// Guards `prepaint` against redundant resizes with identical dimensions and
/// applies leading+trailing debouncing so rapid window drags do not flood `waylode-ptyd`.
#[derive(Debug, Clone)]
pub struct ResizeController {
    last_grid_size: Option<(usize, usize)>,
    last_pty_sent: Option<(u16, u16)>,
    last_pty_sent_at: Option<Instant>,
    pending_pty_size: Option<(u16, u16)>,
    debounce: Duration,
}

impl ResizeController {
    pub fn new(initial_rows: usize, initial_cols: usize, debounce: Duration) -> Self {
        let initial_pty = (
            initial_rows.min(u16::MAX as usize) as u16,
            initial_cols.min(u16::MAX as usize) as u16,
        );
        Self {
            last_grid_size: Some((initial_rows, initial_cols)),
            last_pty_sent: Some(initial_pty),
            last_pty_sent_at: None,
            pending_pty_size: None,
            debounce,
        }
    }

    pub fn debounce_duration(&self) -> Duration {
        self.debounce
    }

    /// Evaluates newly measured `(rows, cols)` at timestamp `now`.
    pub fn on_bounds(&mut self, rows: usize, cols: usize, now: Instant) -> ResizeDecision {
        let grid_changed = self.last_grid_size != Some((rows, cols));
        if grid_changed {
            self.last_grid_size = Some((rows, cols));
            let target = (
                rows.min(u16::MAX as usize) as u16,
                cols.min(u16::MAX as usize) as u16,
            );
            self.pending_pty_size = Some(target);
        }

        let Some(target) = self.pending_pty_size else {
            return ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: None,
                schedule_flush: false,
            };
        };

        if self.last_pty_sent == Some(target) {
            self.pending_pty_size = None;
            return ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: None,
                schedule_flush: false,
            };
        }

        let can_send_now = self
            .last_pty_sent_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.debounce);
        if can_send_now {
            self.last_pty_sent = Some(target);
            self.last_pty_sent_at = Some(now);
            self.pending_pty_size = None;
            ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: Some(target),
                schedule_flush: false,
            }
        } else {
            ResizeDecision {
                resize_grid: grid_changed,
                notify_pty: None,
                schedule_flush: true,
            }
        }
    }

    /// Flushes any buffered PTY resize once the debounce interval has elapsed.
    pub fn flush_pending(&mut self, now: Instant) -> Option<(u16, u16)> {
        let target = self.pending_pty_size?;
        if self.last_pty_sent == Some(target) {
            self.pending_pty_size = None;
            return None;
        }
        let can_send = self
            .last_pty_sent_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.debounce);
        if !can_send {
            return None;
        }
        self.last_pty_sent = Some(target);
        self.last_pty_sent_at = Some(now);
        self.pending_pty_size = None;
        Some(target)
    }
}

fn rgb_to_hsla(c: RgbColor) -> Hsla {
    Hsla::from(Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: 1.0,
    })
}

const BRACKETED_PASTE_START: &str = "\x1b[200~";
const BRACKETED_PASTE_END: &str = "\x1b[201~";

/// Removes embedded bracketed-paste markers (`\x1b[200~` and `\x1b[201~`) to a
/// fixed point so crafted clipboard content cannot break out of a bracketed paste.
fn strip_bracketed_paste_markers(text: &str) -> String {
    let mut current = text.to_owned();
    loop {
        let next = current
            .replace(BRACKETED_PASTE_START, "")
            .replace(BRACKETED_PASTE_END, "");
        if next.len() == current.len() {
            return current;
        }
        current = next;
    }
}

/// Encodes clipboard text for PTY paste, wrapping it in `\x1b[200~` / `\x1b[201~`
/// when `bracketed_paste` is enabled and sanitizing embedded paste-end markers.
pub fn encode_paste_to_pty(text: &str, bracketed_paste: bool) -> Vec<u8> {
    let sanitized = strip_bracketed_paste_markers(text);
    if bracketed_paste {
        let mut out = Vec::with_capacity(
            BRACKETED_PASTE_START.len() + sanitized.len() + BRACKETED_PASTE_END.len(),
        );
        out.extend_from_slice(BRACKETED_PASTE_START.as_bytes());
        out.extend_from_slice(sanitized.as_bytes());
        out.extend_from_slice(BRACKETED_PASTE_END.as_bytes());
        out
    } else {
        sanitized.into_bytes()
    }
}

/// Computes the xterm CSI modifier parameter (`1 + shift + 2*alt + 4*ctrl`) when
/// any modifier is held, or `None` when unmodified.
fn xterm_csi_modifier(shift: bool, alt: bool, control: bool) -> Option<u8> {
    let mask = u8::from(shift) | (u8::from(alt) << 1) | (u8::from(control) << 2);
    if mask == 0 {
        None
    } else {
        Some(1 + mask)
    }
}

fn encode_csi_or_ss3_cursor(
    final_byte: u8,
    app_cursor: bool,
    shift: bool,
    alt: bool,
    control: bool,
) -> Vec<u8> {
    if let Some(m) = xterm_csi_modifier(shift, alt, control) {
        format!("\x1b[1;{m}{}", final_byte as char).into_bytes()
    } else if app_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn encode_tilde_key(code: u8, shift: bool, alt: bool, control: bool) -> Vec<u8> {
    if let Some(m) = xterm_csi_modifier(shift, alt, control) {
        format!("\x1b[{code};{m}~").into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn encode_ss3_fn_key(final_byte: u8, shift: bool, alt: bool, control: bool) -> Vec<u8> {
    if let Some(m) = xterm_csi_modifier(shift, alt, control) {
        format!("\x1b[1;{m}{}", final_byte as char).into_bytes()
    } else {
        vec![0x1b, b'O', final_byte]
    }
}

/// Encodes a GPUI keystroke into raw PTY input bytes.
///
/// Supports `DECCKM` application vs. normal cursor arrows, navigation keys
/// (`Home`, `End`, `PageUp`, `PageDown`, `Delete`, `Insert`), function keys
/// `F1..F12`, `Shift+Tab` (`\x1b[Z`), `Ctrl+a..=z` control bytes, and
/// `Alt+<key>` ESC-prefixed Meta sequences.
pub fn encode_key_to_pty(
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    if platform {
        return None;
    }

    match key {
        "enter" => Some(if alt {
            b"\x1b\r".to_vec()
        } else {
            b"\r".to_vec()
        }),
        "backspace" => Some(if alt {
            b"\x1b\x7f".to_vec()
        } else {
            b"\x7f".to_vec()
        }),
        "tab" => {
            if shift {
                Some(b"\x1b[Z".to_vec())
            } else if alt {
                Some(b"\x1b\t".to_vec())
            } else {
                Some(b"\t".to_vec())
            }
        }
        "escape" => Some(b"\x1b".to_vec()),
        "up" => Some(encode_csi_or_ss3_cursor(
            b'A', app_cursor, shift, alt, control,
        )),
        "down" => Some(encode_csi_or_ss3_cursor(
            b'B', app_cursor, shift, alt, control,
        )),
        "right" => Some(encode_csi_or_ss3_cursor(
            b'C', app_cursor, shift, alt, control,
        )),
        "left" => Some(encode_csi_or_ss3_cursor(
            b'D', app_cursor, shift, alt, control,
        )),
        "home" => Some(encode_csi_or_ss3_cursor(
            b'H', app_cursor, shift, alt, control,
        )),
        "end" => Some(encode_csi_or_ss3_cursor(
            b'F', app_cursor, shift, alt, control,
        )),
        "insert" => Some(encode_tilde_key(2, shift, alt, control)),
        "delete" => Some(encode_tilde_key(3, shift, alt, control)),
        "pageup" => Some(encode_tilde_key(5, shift, alt, control)),
        "pagedown" => Some(encode_tilde_key(6, shift, alt, control)),
        "f1" => Some(encode_ss3_fn_key(b'P', shift, alt, control)),
        "f2" => Some(encode_ss3_fn_key(b'Q', shift, alt, control)),
        "f3" => Some(encode_ss3_fn_key(b'R', shift, alt, control)),
        "f4" => Some(encode_ss3_fn_key(b'S', shift, alt, control)),
        "f5" => Some(encode_tilde_key(15, shift, alt, control)),
        "f6" => Some(encode_tilde_key(17, shift, alt, control)),
        "f7" => Some(encode_tilde_key(18, shift, alt, control)),
        "f8" => Some(encode_tilde_key(19, shift, alt, control)),
        "f9" => Some(encode_tilde_key(20, shift, alt, control)),
        "f10" => Some(encode_tilde_key(21, shift, alt, control)),
        "f11" => Some(encode_tilde_key(23, shift, alt, control)),
        "f12" => Some(encode_tilde_key(24, shift, alt, control)),
        k if control => {
            let ctrl_byte = if k.len() == 1 {
                let b = k.as_bytes()[0].to_ascii_lowercase();
                if b.is_ascii_lowercase() {
                    Some(b - b'a' + 1)
                } else {
                    match b {
                        b'@' => Some(0x00),
                        b'[' => Some(0x1b),
                        b'\\' => Some(0x1c),
                        b']' => Some(0x1d),
                        b'^' | b'6' => Some(0x1e),
                        b'_' | b'-' => Some(0x1f),
                        _ => None,
                    }
                }
            } else if k == "space" {
                Some(0x00)
            } else {
                None
            };
            if let Some(byte) = ctrl_byte {
                if alt {
                    Some(vec![0x1b, byte])
                } else {
                    Some(vec![byte])
                }
            } else {
                key_char.map(|s| s.as_bytes().to_vec())
            }
        }
        k if alt => {
            if let Some(ch) = key_char.filter(|s| s.len() == 1 && s.is_ascii()) {
                Some(vec![0x1b, ch.as_bytes()[0]])
            } else if k.len() == 1 && k.is_ascii() {
                let b = k.as_bytes()[0];
                let out = if shift && b.is_ascii_alphabetic() {
                    b.to_ascii_uppercase()
                } else {
                    b
                };
                Some(vec![0x1b, out])
            } else if k == "space" {
                Some(vec![0x1b, b' '])
            } else {
                None
            }
        }
        _ => key_char.map(|s| s.as_bytes().to_vec()),
    }
}

fn sgr_mouse_button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::Navigate(_) => None,
    }
}

fn sgr_mouse_modifier_bits(alt: bool, control: bool) -> u8 {
    let mut bits = 0u8;
    if alt {
        bits |= 8;
    }
    if control {
        bits |= 16;
    }
    bits
}

/// Encodes a mouse button press or release in SGR 1006 format (`\x1b[<b;x;yM` or `\x1b[<b;x;ym`).
pub fn encode_sgr_mouse_button(
    button: MouseButton,
    pressed: bool,
    col_1based: usize,
    row_1based: usize,
    alt: bool,
    control: bool,
) -> Option<Vec<u8>> {
    let code = sgr_mouse_button_code(button)? | sgr_mouse_modifier_bits(alt, control);
    let suffix = if pressed { 'M' } else { 'm' };
    Some(format!("\x1b[<{code};{col_1based};{row_1based}{suffix}").into_bytes())
}

/// Encodes a mouse drag or motion event in SGR 1006 format (`\x1b[<b;x;yM`).
pub fn encode_sgr_mouse_motion(
    pressed_button: Option<MouseButton>,
    col_1based: usize,
    row_1based: usize,
    alt: bool,
    control: bool,
) -> Vec<u8> {
    let base = pressed_button.and_then(sgr_mouse_button_code).unwrap_or(3);
    let code = (base + 32) | sgr_mouse_modifier_bits(alt, control);
    format!("\x1b[<{code};{col_1based};{row_1based}M").into_bytes()
}

/// Encodes a mouse wheel tick in SGR 1006 format (`\x1b[<64;x;yM` up, `\x1b[<65;x;yM` down).
pub fn encode_sgr_mouse_wheel(
    scroll_up: bool,
    col_1based: usize,
    row_1based: usize,
    alt: bool,
    control: bool,
) -> Vec<u8> {
    let base = if scroll_up { 64u8 } else { 65u8 };
    let code = base | sgr_mouse_modifier_bits(alt, control);
    format!("\x1b[<{code};{col_1based};{row_1based}M").into_bytes()
}

/// Coalesced cross-thread wake signal used by the `waylode-ptyd` reader thread
/// to notify the GPUI foreground view loop whenever new PTY output or session
/// status arrives.
#[derive(Debug, Default)]
pub struct RepaintSignal {
    dirty: AtomicBool,
    closed: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl RepaintSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Marks the terminal state dirty and wakes the GPUI foreground task if waiting.
    /// Repeated calls before the next repaint coalesce into a single wakeup.
    pub fn notify(&self) {
        self.dirty.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().unwrap_or_else(|p| p.into_inner()).take() {
            waker.wake();
        }
    }

    /// Signals that the PTY reader has exited so the foreground task can terminate.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().unwrap_or_else(|p| p.into_inner()).take() {
            waker.wake();
        }
    }

    /// Returns a future resolving to `true` when a repaint was requested or `false`
    /// once the signal is closed with no pending repaint.
    pub fn wait(self: &Arc<Self>) -> RepaintWaitFuture {
        RepaintWaitFuture {
            signal: Arc::clone(self),
        }
    }
}

/// Future returned by [`RepaintSignal::wait`].
pub struct RepaintWaitFuture {
    signal: Arc<RepaintSignal>,
}

impl Future for RepaintWaitFuture {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        if self.signal.dirty.swap(false, Ordering::AcqRel) {
            return Poll::Ready(true);
        }
        if self.signal.closed.load(Ordering::Acquire) {
            return Poll::Ready(false);
        }
        {
            let mut slot = self.signal.waker.lock().unwrap_or_else(|p| p.into_inner());
            *slot = Some(cx.waker().clone());
        }
        // Re-check after storing the waker to prevent lost wakeups.
        if self.signal.dirty.swap(false, Ordering::AcqRel) {
            return Poll::Ready(true);
        }
        if self.signal.closed.load(Ordering::Acquire) {
            return Poll::Ready(false);
        }
        Poll::Pending
    }
}

/// Minimum pointer travel (in pixels) before a single-click press promotes
/// into an active cell selection drag while still on the same cell.
const SELECTION_DRAG_THRESHOLD_PX: f32 = 4.0;

/// Maximum number of lines scrolled per mouse-move event during edge drag-scroll.
const EDGE_DRAG_SCROLL_MAX_LINES: isize = 5;

/// Outcome of routing an IME commit through [`route_ime_commit`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum ImeCommitAction {
    /// Committed text was appended to the Find Bar query (do not forward to PTY).
    AppendedToFindBar,
    /// Committed text should be forwarded to the PTY.
    WriteToPty(Vec<u8>),
    /// Nothing to forward (empty commit).
    None,
}

/// Routes a committed IME string either into the Find Bar query (stripping
/// carriage returns and newlines and rerunning search) when the Find Bar is
/// open, or to the PTY when closed.
fn route_ime_commit(state: &mut TerminalPaneState, text: &str) -> ImeCommitAction {
    let committed = state.ime.commit(text);
    if committed.is_empty() {
        return ImeCommitAction::None;
    }
    if state.find_bar.open {
        let mut q = state.find_bar.query.clone();
        for ch in committed.chars() {
            if ch != '\r' && ch != '\n' {
                q.push(ch);
            }
        }
        state.find_bar.set_query(&q);
        state.run_search();
        ImeCommitAction::AppendedToFindBar
    } else {
        ImeCommitAction::WriteToPty(committed.into_bytes())
    }
}

/// Toggles Find Bar case sensitivity and reruns the active search.
fn toggle_find_case_sensitive(state: &mut TerminalPaneState) {
    let next = !state.find_bar.case_sensitive;
    state.find_bar.set_case_sensitive(next);
    state.run_search();
}

/// Pure snapshot of keyboard modifiers used by [`dispatch_key_down`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct KeyModifiersSnapshot {
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
}

/// Outcome of [`dispatch_key_down`] for a key-down event.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyDispatchAction {
    /// Event was consumed (or suppressed during IME composition / Find Bar focus).
    Consumed { notify: bool },
    /// Copy the active selection to the clipboard.
    CopySelection,
    /// Paste clipboard text into the Find Bar (if open) or PTY.
    PasteClipboard,
    /// Write encoded terminal bytes to the PTY.
    WriteToPty(Vec<u8>),
}

/// Pure key-down dispatcher separating IME preedit guard, clipboard/find-bar
/// shortcuts, Find Bar input trapping, viewport page-scrolling, and PTY encoding.
fn dispatch_key_down(
    state: &mut TerminalPaneState,
    key: &str,
    key_char: Option<&str>,
    mods: KeyModifiersSnapshot,
) -> KeyDispatchAction {
    // Never dispatch keystrokes while an OS IME composition is active so
    // candidate-navigation and confirmation keys cannot leak to the PTY.
    if !state.ime.preedit.is_empty() {
        return KeyDispatchAction::Consumed { notify: false };
    }

    // Explicit Copy action: Cmd+C (macOS) or Ctrl+Shift+C (Linux/Windows).
    // Keeps automatic select-to-copy opt-in while allowing users to copy selections.
    if key.eq_ignore_ascii_case("c")
        && ((mods.platform && !mods.control) || (mods.control && mods.shift && !mods.platform))
    {
        return KeyDispatchAction::CopySelection;
    }

    // Explicit Paste action: Cmd+V (macOS) or Ctrl+Shift+V (Linux/Windows).
    if key.eq_ignore_ascii_case("v")
        && ((mods.platform && !mods.control) || (mods.control && mods.shift && !mods.platform))
    {
        return KeyDispatchAction::PasteClipboard;
    }

    // Toggle in-pane Find Bar with Cmd+F (macOS) or Ctrl+Shift+F.
    if key.eq_ignore_ascii_case("f") && (mods.platform || (mods.control && mods.shift)) {
        if state.find_bar.open {
            state.find_bar.close();
        } else {
            state.find_bar.open();
        }
        return KeyDispatchAction::Consumed { notify: true };
    }

    // Escape closes Find Bar if open.
    if key == "escape" && state.find_bar.open {
        state.find_bar.close();
        return KeyDispatchAction::Consumed { notify: true };
    }

    // When Find Bar is open, trap all remaining keystrokes so arrows, Tab,
    // Delete, Ctrl+C, etc. never fall through to the PTY.
    if state.find_bar.open {
        if key == "enter" {
            if mods.shift {
                state.find_previous_match();
            } else {
                state.find_next_match();
            }
            return KeyDispatchAction::Consumed { notify: true };
        }
        if key == "backspace" {
            let mut q = state.find_bar.query.clone();
            q.pop();
            state.find_bar.set_query(&q);
            state.run_search();
            return KeyDispatchAction::Consumed { notify: true };
        }
        // Alt+C toggles case-sensitive search inside the Find Bar.
        if key.eq_ignore_ascii_case("c") && mods.alt && !mods.control && !mods.platform {
            toggle_find_case_sensitive(state);
            return KeyDispatchAction::Consumed { notify: true };
        }
        if !mods.control && !mods.platform {
            if let Some(ch) = key_char {
                let mut q = state.find_bar.query.clone();
                let mut appended = false;
                for c in ch.chars() {
                    if c != '\r' && c != '\n' {
                        q.push(c);
                        appended = true;
                    }
                }
                if appended {
                    state.find_bar.set_query(&q);
                    state.run_search();
                    return KeyDispatchAction::Consumed { notify: true };
                }
            }
        }
        return KeyDispatchAction::Consumed { notify: false };
    }

    // Shift+PageUp / Shift+PageDown scroll the primary screen viewport by one page
    // and leave the alternate screen untouched.
    if mods.shift
        && !mods.control
        && !mods.alt
        && !mods.platform
        && (key == "pageup" || key == "pagedown")
    {
        if !state.is_alt_screen() {
            let delta_pages = if key == "pageup" { 1 } else { -1 };
            state.scroll_page(delta_pages);
            return KeyDispatchAction::Consumed { notify: true };
        }
        return KeyDispatchAction::Consumed { notify: false };
    }

    // Ordinary terminal keystrokes -> PTY.
    let bytes = encode_key_to_pty(
        key,
        key_char,
        mods.control,
        mods.alt,
        mods.shift,
        mods.platform,
        state.app_cursor_mode(),
    );
    match bytes {
        Some(payload) => KeyDispatchAction::WriteToPty(payload),
        None => KeyDispatchAction::Consumed { notify: false },
    }
}

/// Returns `true` when pointer motion from a single-click anchor has either
/// entered a different grid cell or travelled at least [`SELECTION_DRAG_THRESHOLD_PX`].
fn should_promote_pending_drag(
    anchor: GridPoint,
    down_x: f32,
    down_y: f32,
    cur_point: GridPoint,
    cur_x: f32,
    cur_y: f32,
) -> bool {
    if cur_point != anchor {
        return true;
    }
    let dx = cur_x - down_x;
    let dy = cur_y - down_y;
    (dx * dx + dy * dy) >= (SELECTION_DRAG_THRESHOLD_PX * SELECTION_DRAG_THRESHOLD_PX)
}

/// Computes the clamped scrollback line delta (positive = up into history,
/// negative = down toward live output) when a selection drag moves above or
/// below the terminal viewport bounds on the primary screen.
///
/// Returns `0` inside the viewport, on the alternate screen, or for degenerate bounds.
fn edge_drag_scroll_delta(
    pointer_y: f32,
    bounds_top: f32,
    bounds_height: f32,
    cell_height_px: f32,
    is_alt_screen: bool,
) -> isize {
    if is_alt_screen
        || !pointer_y.is_finite()
        || !bounds_top.is_finite()
        || !bounds_height.is_finite()
        || bounds_height <= 0.0
    {
        return 0;
    }
    let bounds_bottom = bounds_top + bounds_height;
    let cell_h = if cell_height_px.is_finite() && cell_height_px > 0.0 {
        cell_height_px.max(1.0)
    } else {
        1.0
    };
    if pointer_y < bounds_top {
        let overshoot = bounds_top - pointer_y;
        let lines = (overshoot / cell_h).ceil() as isize;
        lines.clamp(1, EDGE_DRAG_SCROLL_MAX_LINES)
    } else if pointer_y > bounds_bottom {
        let overshoot = pointer_y - bounds_bottom;
        let lines = (overshoot / cell_h).ceil() as isize;
        -lines.clamp(1, EDGE_DRAG_SCROLL_MAX_LINES)
    } else {
        0
    }
}

fn pixel_to_grid_with_state(
    state: &TerminalPaneState,
    last_bounds: Bounds<Pixels>,
    pos: Point<Pixels>,
) -> GridPoint {
    let rel_x = f32::from(pos.x - last_bounds.origin.x);
    let rel_y = f32::from(pos.y - last_bounds.origin.y);
    let (screen_row, col) = pixel_offset_to_cell(
        rel_x,
        rel_y,
        state.cell_width_px,
        state.cell_height_px,
        state.rows(),
        state.cols(),
    );
    let offset = state.display_offset() as i32;
    GridPoint {
        line: (screen_row as i32) - offset,
        col,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SelectionDragMode {
    PendingCell {
        anchor: GridPoint,
        down_x: f32,
        down_y: f32,
    },
    Cell(GridPoint),
    Word(SelectionRange),
    Line(SelectionRange),
}

/// GPUI view owning a `TerminalPaneState`, explicit monospace font configuration,
/// cached resolved [`Font`] and [`MeasuredCellMetrics`], bounded row-level [`ShapedRowCache`],
/// focus handle, and PTY write/resize callbacks.
pub struct TerminalPaneView {
    state: Arc<Mutex<TerminalPaneState>>,
    font_config: TerminalFontConfig,
    cached_base_font: Font,
    cached_metrics: Option<MeasuredCellMetrics>,
    shaped_row_cache: Rc<RefCell<ShapedRowCache>>,
    focus_handle: FocusHandle,
    pty_write: PtyWriteCallback,
    pty_resize: PtyResizeCallback,
    resize_controller: ResizeController,
    pending_resize_flush: Option<Task<()>>,
    selection_drag: Option<SelectionDragMode>,
    mouse_reported_down: Option<MouseButton>,
    last_mouse_cell: Option<(usize, usize)>,
    last_bounds: Bounds<Pixels>,
}

impl TerminalPaneView {
    pub fn new(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_resize_and_repaint_signal(
            state,
            pty_write,
            Arc::new(|_rows: u16, _cols: u16| {}),
            None,
            false,
            cx,
        )
    }

    /// Creates a `TerminalPaneView` wired to a live PTY resize callback.
    pub fn with_resize(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        pty_resize: PtyResizeCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_resize_and_repaint_signal(state, pty_write, pty_resize, None, false, cx)
    }

    /// Creates a `TerminalPaneView` wired to an optional cross-thread [`RepaintSignal`]
    /// so incoming `waylode-ptyd` frames trigger live Metal/Vulkan window repaints.
    pub fn new_with_repaint_signal(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        repaint_signal: Option<Arc<RepaintSignal>>,
        exit_on_session_end: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_resize_and_repaint_signal(
            state,
            pty_write,
            Arc::new(|_rows: u16, _cols: u16| {}),
            repaint_signal,
            exit_on_session_end,
            cx,
        )
    }

    /// Creates a `TerminalPaneView` wired to both a live PTY resize callback and an
    /// optional cross-thread [`RepaintSignal`] for live `waylode-ptyd` repaints.
    pub fn with_resize_and_repaint_signal(
        state: Arc<Mutex<TerminalPaneState>>,
        pty_write: PtyWriteCallback,
        pty_resize: PtyResizeCallback,
        repaint_signal: Option<Arc<RepaintSignal>>,
        exit_on_session_end: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_font_config(
            state,
            TerminalFontConfig::default(),
            pty_write,
            pty_resize,
            repaint_signal,
            exit_on_session_end,
            cx,
        )
    }

    /// Creates a `TerminalPaneView` with an explicit monospace [`TerminalFontConfig`],
    /// live PTY callbacks, and an optional cross-thread [`RepaintSignal`].
    pub fn with_font_config(
        state: Arc<Mutex<TerminalPaneState>>,
        font_config: TerminalFontConfig,
        pty_write: PtyWriteCallback,
        pty_resize: PtyResizeCallback,
        repaint_signal: Option<Arc<RepaintSignal>>,
        exit_on_session_end: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let (initial_rows, initial_cols) = {
            let st = state.lock().unwrap_or_else(|p| p.into_inner());
            (st.rows(), st.cols())
        };
        if let Some(signal) = repaint_signal {
            let state_for_task = Arc::clone(&state);
            cx.spawn(async move |this, cx| {
                while signal.wait().await {
                    let ended = state_for_task
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .session_ended;
                    if this.update(cx, |_view, cx| cx.notify()).is_err() {
                        break;
                    }
                    if exit_on_session_end && ended {
                        cx.update(|cx| cx.quit());
                        break;
                    }
                }
                if exit_on_session_end {
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        }
        let cached_base_font = font_config.to_gpui_font();
        Self {
            state,
            font_config,
            cached_base_font,
            cached_metrics: None,
            shaped_row_cache: Rc::new(RefCell::new(ShapedRowCache::new(
                DEFAULT_SHAPED_ROW_CACHE_CAPACITY,
            ))),
            focus_handle: cx.focus_handle(),
            pty_write,
            pty_resize,
            resize_controller: ResizeController::new(
                initial_rows,
                initial_cols,
                Duration::from_millis(PTY_RESIZE_DEBOUNCE_MS),
            ),
            pending_resize_flush: None,
            selection_drag: None,
            mouse_reported_down: None,
            last_mouse_cell: None,
            last_bounds: Bounds::default(),
        }
    }

    /// Returns the active monospace font configuration.
    pub fn font_config(&self) -> &TerminalFontConfig {
        &self.font_config
    }

    /// Updates the active monospace font configuration, rebuilds the cached [`Font`],
    /// invalidates cached metrics and shaped rows, and schedules a repaint.
    pub fn set_font_config(&mut self, font_config: TerminalFontConfig, cx: &mut Context<Self>) {
        if self.font_config != font_config {
            self.font_config = font_config;
            self.cached_base_font = self.font_config.to_gpui_font();
            self.cached_metrics = None;
            self.shaped_row_cache.borrow_mut().clear();
            cx.notify();
        }
    }

    /// Updates the terminal font size in logical pixels, invalidating cached glyphs.
    pub fn set_font_size_px(&mut self, font_size_px: f32, cx: &mut Context<Self>) {
        let next = TerminalFontConfig::new(self.font_config.family.clone(), font_size_px)
            .with_ligatures(self.font_config.ligatures);
        self.set_font_config(next, cx);
    }

    /// Returns current row-level shaped-line cache diagnostics.
    pub fn shaped_row_cache_stats(&self) -> ShapedCellCacheStats {
        self.shaped_row_cache.borrow().stats()
    }

    /// Returns current shaped cache diagnostics (delegates to the row-level cache).
    pub fn shaped_cell_cache_stats(&self) -> ShapedCellCacheStats {
        self.shaped_row_cache.borrow().stats()
    }

    fn apply_measured_metrics_and_resize(
        &mut self,
        metrics: MeasuredCellMetrics,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.cached_metrics = Some(metrics);
        self.shaped_row_cache.borrow_mut().sync_metrics(
            metrics.font_id,
            metrics.font_size_px,
            metrics.scale_factor,
            self.font_config.ligatures,
        );
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.set_cell_metrics(metrics.cell_width_px, metrics.cell_height_px);
        }
        self.handle_bounds_resize(bounds, cx);
    }

    fn handle_bounds_resize(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.last_bounds = bounds;
        let (cell_w, cell_h) = {
            let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (st.cell_width_px, st.cell_height_px)
        };
        let Some((rows, cols)) = bounds_to_grid_size(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            cell_w,
            cell_h,
        ) else {
            return;
        };

        let decision = self.resize_controller.on_bounds(rows, cols, Instant::now());
        if decision.resize_grid {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.resize(rows, cols);
        }
        if let Some((pty_rows, pty_cols)) = decision.notify_pty {
            self.pending_resize_flush = None;
            (self.pty_resize)(pty_rows, pty_cols);
        } else if decision.schedule_flush && self.pending_resize_flush.is_none() {
            let delay = self.resize_controller.debounce_duration();
            self.pending_resize_flush = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |view, _cx| {
                    view.pending_resize_flush = None;
                    if let Some((pty_rows, pty_cols)) =
                        view.resize_controller.flush_pending(Instant::now())
                    {
                        (view.pty_resize)(pty_rows, pty_cols);
                    }
                });
            }));
        }
    }

    pub fn state(&self) -> Arc<Mutex<TerminalPaneState>> {
        Arc::clone(&self.state)
    }

    fn pixel_to_grid(&self, pos: Point<Pixels>) -> GridPoint {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        pixel_to_grid_with_state(&state, self.last_bounds, pos)
    }

    fn pixel_to_screen_cell_1based(&self, pos: Point<Pixels>) -> (usize, usize) {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let rel_x = f32::from(pos.x - self.last_bounds.origin.x);
        let rel_y = f32::from(pos.y - self.last_bounds.origin.y);
        let (row, col) = pixel_offset_to_cell(
            rel_x,
            rel_y,
            state.cell_width_px,
            state.cell_height_px,
            state.rows(),
            state.cols(),
        );
        (col + 1, row + 1)
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = KeyModifiersSnapshot {
            control: event.keystroke.modifiers.control,
            alt: event.keystroke.modifiers.alt,
            shift: event.keystroke.modifiers.shift,
            platform: event.keystroke.modifiers.platform,
        };

        let action = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            dispatch_key_down(&mut state, key, event.keystroke.key_char.as_deref(), mods)
        };

        match action {
            KeyDispatchAction::Consumed { notify } => {
                if notify {
                    cx.notify();
                }
            }
            KeyDispatchAction::CopySelection => {
                let selected = {
                    let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    state.selected_text()
                };
                if let Some(text) = selected.filter(|s| !s.is_empty()) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            }
            KeyDispatchAction::PasteClipboard => {
                let Some(text) = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .filter(|s| !s.is_empty())
                else {
                    return;
                };

                let (find_open, bracketed_paste) = {
                    let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    if state.find_bar.open {
                        let mut q = state.find_bar.query.clone();
                        for ch in text.chars() {
                            if ch != '\r' && ch != '\n' {
                                q.push(ch);
                            }
                        }
                        state.find_bar.set_query(&q);
                        state.run_search();
                        (true, false)
                    } else {
                        (false, state.bracketed_paste_mode())
                    }
                };

                if find_open {
                    cx.notify();
                } else {
                    let payload = encode_paste_to_pty(&text, bracketed_paste);
                    if !payload.is_empty() {
                        (self.pty_write)(&payload);
                    }
                }
            }
            KeyDispatchAction::WriteToPty(payload) => {
                (self.pty_write)(&payload);
            }
        }
    }

    fn handle_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (lines, forward_sgr) = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let lines = match event.delta {
                ScrollDelta::Lines(delta) => delta.y.round() as isize,
                ScrollDelta::Pixels(delta) => {
                    let cell_h = state.cell_height_px.max(1.0);
                    (f32::from(delta.y) / cell_h).round() as isize
                }
            };
            let forward_sgr =
                !event.modifiers.shift && state.mouse_reporting_active() && state.sgr_mouse();
            (lines, forward_sgr)
        };

        if lines == 0 {
            return;
        }

        if forward_sgr {
            let (col, row) = self.pixel_to_screen_cell_1based(event.position);
            let scroll_up = lines > 0;
            let ticks = lines.unsigned_abs().min(10);
            let seq = encode_sgr_mouse_wheel(
                scroll_up,
                col,
                row,
                event.modifiers.alt,
                event.modifiers.control,
            );
            for _ in 0..ticks {
                (self.pty_write)(&seq);
            }
            return;
        }

        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.scroll_lines(lines);
        cx.notify();
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);

        let forward_sgr = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            !event.modifiers.shift && state.mouse_reporting_active() && state.sgr_mouse()
        };

        if forward_sgr {
            let (col, row) = self.pixel_to_screen_cell_1based(event.position);
            if let Some(seq) = encode_sgr_mouse_button(
                event.button,
                true,
                col,
                row,
                event.modifiers.alt,
                event.modifiers.control,
            ) {
                self.mouse_reported_down = Some(event.button);
                self.last_mouse_cell = Some((col, row));
                (self.pty_write)(&seq);
            }
            return;
        }

        if event.button == MouseButton::Left {
            let pt = self.pixel_to_grid(event.position);
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.select_to_copy.on_pointer_down(0);
            match event.click_count {
                2 => {
                    let word = state.word_selection_at(pt);
                    self.selection_drag = Some(SelectionDragMode::Word(word));
                    state.set_selection(Some(word));
                    let sel_text = state.selected_text();
                    let _ = state
                        .select_to_copy
                        .on_selection_change(sel_text.as_deref());
                }
                3 => {
                    let line = state.logical_line_selection_at(pt);
                    self.selection_drag = Some(SelectionDragMode::Line(line));
                    state.set_selection(Some(line));
                    let sel_text = state.selected_text();
                    let _ = state
                        .select_to_copy
                        .on_selection_change(sel_text.as_deref());
                }
                _ => {
                    self.selection_drag = Some(SelectionDragMode::PendingCell {
                        anchor: pt,
                        down_x: f32::from(event.position.x),
                        down_y: f32::from(event.position.y),
                    });
                    state.set_selection(None);
                }
            }
            cx.notify();
        }
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(drag_mode) = self.selection_drag {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let active_mode = match drag_mode {
                SelectionDragMode::PendingCell {
                    anchor,
                    down_x,
                    down_y,
                } => {
                    let cur_before_scroll =
                        pixel_to_grid_with_state(&state, self.last_bounds, event.position);
                    if !should_promote_pending_drag(
                        anchor,
                        down_x,
                        down_y,
                        cur_before_scroll,
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                    ) {
                        return;
                    }
                    let promoted = SelectionDragMode::Cell(anchor);
                    self.selection_drag = Some(promoted);
                    promoted
                }
                other => other,
            };

            let scroll_delta = edge_drag_scroll_delta(
                f32::from(event.position.y),
                f32::from(self.last_bounds.origin.y),
                f32::from(self.last_bounds.size.height),
                state.cell_height_px,
                state.is_alt_screen(),
            );
            if scroll_delta != 0 {
                state.scroll_lines(scroll_delta);
            }

            let cur = pixel_to_grid_with_state(&state, self.last_bounds, event.position);
            let range = match active_mode {
                SelectionDragMode::PendingCell { anchor, .. } | SelectionDragMode::Cell(anchor) => {
                    SelectionRange::ordered(anchor, cur)
                }
                SelectionDragMode::Word(anchor_word) => {
                    let cur_word = state.word_selection_at(cur);
                    SelectionRange {
                        start: anchor_word.start.min(cur_word.start),
                        end: anchor_word.end.max(cur_word.end),
                    }
                }
                SelectionDragMode::Line(anchor_line) => {
                    let cur_line = state.logical_line_selection_at(cur);
                    SelectionRange {
                        start: anchor_line.start.min(cur_line.start),
                        end: anchor_line.end.max(cur_line.end),
                    }
                }
            };
            state.set_selection(Some(range));
            let sel_text = state.selected_text();
            let _ = state
                .select_to_copy
                .on_selection_change(sel_text.as_deref());
            drop(state);
            cx.notify();
            return;
        }

        if event.modifiers.shift {
            return;
        }

        let (report_motion, report_drag, sgr) = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (state.mouse_motion(), state.mouse_drag(), state.sgr_mouse())
        };
        if !sgr {
            return;
        }

        let pressed = event.pressed_button.or(self.mouse_reported_down);
        let should_report =
            report_motion || (report_drag && pressed.and_then(sgr_mouse_button_code).is_some());
        if !should_report {
            return;
        }

        let cell = self.pixel_to_screen_cell_1based(event.position);
        if self.last_mouse_cell == Some(cell) {
            return;
        }
        self.last_mouse_cell = Some(cell);
        let seq = encode_sgr_mouse_motion(
            pressed,
            cell.0,
            cell.1,
            event.modifiers.alt,
            event.modifiers.control,
        );
        (self.pty_write)(&seq);
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left && self.selection_drag.take().is_some() {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let sel_text = state.selected_text();
            if let Some(copied) = state.select_to_copy.on_pointer_up(sel_text.as_deref()) {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copied));
            }
            cx.notify();
            return;
        }

        let was_reported = self.mouse_reported_down == Some(event.button);
        if was_reported {
            self.mouse_reported_down = None;
            self.last_mouse_cell = None;
        }

        let forward_sgr = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (was_reported || !event.modifiers.shift)
                && state.mouse_reporting_active()
                && state.sgr_mouse()
        };
        if forward_sgr {
            let (col, row) = self.pixel_to_screen_cell_1based(event.position);
            if let Some(seq) = encode_sgr_mouse_button(
                event.button,
                false,
                col,
                row,
                event.modifiers.alt,
                event.modifiers.control,
            ) {
                (self.pty_write)(&seq);
            }
        }
    }
}

impl Focusable for TerminalPaneView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalPaneView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let utf16: Vec<u16> = state.ime.preedit.encode_utf16().collect();
        let start = range.start.min(utf16.len());
        let end = range.end.min(utf16.len());
        *adjusted_range = Some(start..end);
        String::from_utf16(&utf16[start..end]).ok()
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        Some(UTF16Selection {
            range: state.ime.selected_range_utf16.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.ime.marked_range_utf16.clone()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.ime.unmark();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            route_ime_commit(&mut state, text)
        };
        if let ImeCommitAction::WriteToPty(payload) = action {
            (self.pty_write)(&payload);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.ime.set_marked(new_text, new_selected_range);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (row, col) = state.cursor_point();
        let screen_row = row.saturating_add(state.display_offset());
        Some(cell_bounds(
            element_bounds.origin,
            col,
            screen_row,
            state.cell_width_px,
            state.cell_height_px,
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let grid_pt = self.pixel_to_grid(point);
        Some(grid_pt.col)
    }
}

impl Render for TerminalPaneView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (find_open, find_case_sensitive, find_query_and_counts, scrolled_back, session_status) = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let count = state.find_bar.matches.len();
            let active = state.find_bar.active_index.map(|i| i + 1).unwrap_or(0);
            let cap = if state.find_bar.truncated {
                format!("{SEARCH_HIGHLIGHT_LIMIT}+")
            } else {
                count.to_string()
            };
            let query_and_counts = format!(": {} ({active}/{cap})", state.find_bar.query);
            (
                state.find_bar.open,
                state.find_bar.case_sensitive,
                query_and_counts,
                state.is_scrolled_back(),
                state.session_status.clone(),
            )
        };

        let view_entity = cx.entity();
        let grid_element = TerminalGridElement {
            view: view_entity,
            state: Arc::clone(&self.state),
            font_config: self.font_config.clone(),
            base_font: self.cached_base_font.clone(),
            cached_metrics: self.cached_metrics,
            last_bounds: self.last_bounds,
            shaped_row_cache: Rc::clone(&self.shaped_row_cache),
            focus_handle: self.focus_handle.clone(),
        };

        let mut root = div()
            .id("waylode-gpui-terminal-pane")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0d1117))
            .text_color(rgb(0xe6edf3))
            .font_family(self.font_config.family.clone())
            .text_size(px(self.font_config.font_size_px))
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::handle_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::handle_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::handle_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::handle_mouse_up));

        if find_open {
            let (badge_label, badge_bg, badge_fg) = if find_case_sensitive {
                ("[Aa]", rgb(0x1f6feb), rgb(0xffffff))
            } else {
                ("[aa]", rgb(0x21262d), rgb(0x8b949e))
            };
            let case_badge = div()
                .id("waylode-find-case-toggle")
                .px_1()
                .rounded_sm()
                .bg(badge_bg)
                .text_color(badge_fg)
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        cx.stop_propagation();
                        {
                            let mut state = this.state.lock().unwrap_or_else(|p| p.into_inner());
                            toggle_find_case_sensitive(&mut state);
                        }
                        cx.notify();
                    }),
                )
                .child(badge_label);

            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x161b22))
                    .text_color(rgb(0xe6edf3))
                    .child("Find ")
                    .child(case_badge)
                    .child(SharedString::from(find_query_and_counts)),
            );
        }

        if let Some(status) = session_status {
            root = root.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x3b1d1d))
                    .text_color(rgb(0xfca5a5))
                    .child(SharedString::from(status)),
            );
        }

        if scrolled_back {
            root = root.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x1f2937))
                    .text_color(rgb(0x93c5fd))
                    .child("Scrolled back (bottom-pin guard active)"),
            );
        }

        root.child(grid_element)
    }
}

/// Custom GPUI `Element` rendering the terminal grid and exposing baseline AccessKit metadata.
pub struct TerminalGridElement {
    view: Entity<TerminalPaneView>,
    state: Arc<Mutex<TerminalPaneState>>,
    font_config: TerminalFontConfig,
    base_font: Font,
    cached_metrics: Option<MeasuredCellMetrics>,
    last_bounds: Bounds<Pixels>,
    shaped_row_cache: Rc<RefCell<ShapedRowCache>>,
    focus_handle: FocusHandle,
}

pub struct TerminalGridPrepaint {
    snapshot: CachedViewportSnapshot,
    base_font: Font,
    metrics: MeasuredCellMetrics,
    ime_preedit: String,
}

impl Element for TerminalGridElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalGridPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(SharedString::from("waylode-terminal-grid")))
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = gpui::relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let font_size_px = self.font_config.font_size_px;
        let scale_factor = window.scale_factor();
        let (metrics, metrics_changed) = match self.cached_metrics {
            Some(cached)
                if cached.font_size_px.to_bits() == font_size_px.to_bits()
                    && cached.scale_factor.to_bits() == scale_factor.to_bits() =>
            {
                (cached, false)
            }
            _ => (
                measure_monospace_cell_metrics(
                    window.text_system(),
                    &self.base_font,
                    px(font_size_px),
                    scale_factor,
                ),
                true,
            ),
        };

        if metrics_changed || bounds != self.last_bounds {
            self.view.update(cx, |view, cx| {
                view.apply_measured_metrics_and_resize(metrics, bounds, cx);
            });
        }

        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let snapshot = state.cached_viewport_snapshot();
        let ime_preedit = state.ime.preedit.clone();
        TerminalGridPrepaint {
            snapshot,
            base_font: self.base_font.clone(),
            metrics,
            ime_preedit,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cell_w = prepaint.metrics.cell_width_px;
        let cell_h = prepaint.metrics.cell_height_px;
        let font_size = px(prepaint.metrics.font_size_px);

        // 1. Register manual GPUI EntityInputHandler for IME composition.
        window.handle_input(
            &self.focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        // 2. Default viewport background fill.
        window.paint_quad(fill(bounds, rgb_to_hsla(DEFAULT_BG)));

        // 3. Per-cell non-default background quads (ANSI/256/truecolor/inverse fills).
        for (row_idx, row) in prepaint.snapshot.rows.iter().enumerate() {
            if row.bg_runs.is_empty() {
                continue;
            }
            for bg_run in &row.bg_runs {
                let quad_origin =
                    cell_origin(bounds.origin, bg_run.start_col, row_idx, cell_w, cell_h);
                let quad_size = size(px(bg_run.col_len as f32 * cell_w), px(cell_h));
                window.paint_quad(fill(
                    Bounds::new(quad_origin, quad_size),
                    rgb_to_hsla(bg_run.color),
                ));
            }
        }

        // 4. Selection and search-match highlight quads (distinct colors per kind).
        for rect in &prepaint.snapshot.highlights {
            let color = match rect.kind {
                HighlightKind::SearchMatch => hsla(0.12, 0.85, 0.50, 0.30),
                HighlightKind::ActiveSearchMatch => hsla(0.08, 0.95, 0.55, 0.55),
                HighlightKind::Selection => hsla(0.58, 0.85, 0.55, 0.35),
            };
            let quad_origin = cell_origin(bounds.origin, rect.start_col, rect.row, cell_w, cell_h);
            let quad_size = size(
                px((rect.end_col - rect.start_col) as f32 * cell_w),
                px(cell_h),
            );
            window.paint_quad(fill(Bounds::new(quad_origin, quad_size), color));
        }

        // 5. Row-level cached ShapedLine painting (at most 1 ShapedLine::paint() call per
        //    pure-ASCII row, with column-anchored segments for wide CJK/emoji/combining rows).
        {
            let ligatures = self.font_config.ligatures;
            let mut cache = self.shaped_row_cache.borrow_mut();
            cache.sync_metrics(
                prepaint.metrics.font_id,
                prepaint.metrics.font_size_px,
                prepaint.metrics.scale_factor,
                ligatures,
            );
            for (row_idx, row) in prepaint.snapshot.rows.iter().enumerate() {
                if row.cells.is_empty() {
                    continue;
                }
                let key = ShapedRowKey::new(
                    row.content_hash,
                    prepaint.metrics.font_id,
                    prepaint.metrics.font_size_px,
                    prepaint.metrics.scale_factor,
                    ligatures,
                );
                let shaped_row = cache.get_or_insert_with(key, || {
                    shape_terminal_row(
                        window.text_system(),
                        &prepaint.base_font,
                        font_size,
                        cell_w,
                        &row.cells,
                        ligatures,
                    )
                });
                for segment in &shaped_row.segments {
                    let origin =
                        cell_origin(bounds.origin, segment.start_col, row_idx, cell_w, cell_h);
                    let _ =
                        segment
                            .shaped
                            .paint(origin, px(cell_h), TextAlign::Left, None, window, cx);
                }
            }
        }

        // 6. Paint cursor block when visible inside the current viewport.
        let cursor_screen_row = prepaint
            .snapshot
            .cursor
            .0
            .saturating_add(prepaint.snapshot.display_offset);
        let cursor_origin = cell_origin(
            bounds.origin,
            prepaint.snapshot.cursor.1,
            cursor_screen_row,
            cell_w,
            cell_h,
        );
        if prepaint.snapshot.cursor_visible && cursor_screen_row < prepaint.snapshot.screen_rows {
            window.paint_quad(fill(
                Bounds::new(cursor_origin, size(px(cell_w), px(cell_h))),
                hsla(0.58, 0.90, 0.65, 0.75),
            ));
        }

        // 7. Paint active IME preedit underline at cursor using the same measured monospace font.
        if !prepaint.ime_preedit.is_empty() && cursor_screen_row < prepaint.snapshot.screen_rows {
            let preedit_color = hsla(0.14, 0.95, 0.75, 1.0);
            let run = TextRun {
                len: prepaint.ime_preedit.len(),
                font: prepaint.base_font.clone(),
                color: preedit_color,
                background_color: Some(hsla(0.60, 0.30, 0.20, 0.90)),
                underline: Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(preedit_color),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(prepaint.ime_preedit.clone()),
                font_size,
                &[run],
                None,
            );
            let _ = shaped.paint(cursor_origin, px(cell_h), TextAlign::Left, None, window, cx);
        }

        // 8. Record live paint-to-paint frame interval into OSC 7700 FrameProbe AFTER
        //    all styled spans, backgrounds, highlights, cursor, and IME preedit paint,
        //    and request the next vsync animation frame while probing so both idle
        //    calibration and active redraws populate real GPU paint intervals.
        let now = Instant::now();
        let probe_running = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.frame_probe.record_paint_at(now);
            state.frame_probe.is_running()
        };
        if probe_running {
            window.request_animation_frame();
        }
    }

    fn a11y_role(&self) -> Option<A11yRole> {
        Some(A11yRole::Terminal)
    }

    fn write_a11y_info(&self, node: &mut A11yNode) {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let snap = state.a11y_snapshot();
        node.set_label(snap.label);
        node.set_value(snap.visible_text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_key_to_pty_maps_ctrl_c_and_special_keys() {
        // GPUI leaves key_char as None for Ctrl+C on macOS and Linux.
        assert_eq!(
            encode_key_to_pty("c", None, true, false, false, false, false),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_key_to_pty("d", None, true, false, false, false, false),
            Some(vec![0x04])
        );
        assert_eq!(
            encode_key_to_pty("z", None, true, false, false, false, false),
            Some(vec![0x1a])
        );
        assert_eq!(
            encode_key_to_pty("enter", None, false, false, false, false, false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("a", Some("a"), false, false, false, false, false),
            Some(b"a".to_vec())
        );
        // Platform (Cmd) shortcuts never leak raw bytes to the PTY.
        assert_eq!(
            encode_key_to_pty("v", Some("v"), false, false, false, true, false),
            None
        );
    }

    #[test]
    fn encode_key_to_pty_maps_decckm_navigation_function_shift_tab_and_alt_keys() {
        // Normal vs DECCKM application cursor arrows.
        assert_eq!(
            encode_key_to_pty("up", None, false, false, false, false, false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("down", None, false, false, false, false, false),
            Some(b"\x1b[B".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("right", None, false, false, false, false, false),
            Some(b"\x1b[C".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("left", None, false, false, false, false, false),
            Some(b"\x1b[D".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("up", None, false, false, false, false, true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("down", None, false, false, false, false, true),
            Some(b"\x1bOB".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("right", None, false, false, false, false, true),
            Some(b"\x1bOC".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("left", None, false, false, false, false, true),
            Some(b"\x1bOD".to_vec())
        );
        // Modified arrow uses xterm CSI modifier form regardless of DECCKM.
        assert_eq!(
            encode_key_to_pty("right", None, true, false, false, false, true),
            Some(b"\x1b[1;5C".to_vec())
        );

        // Navigation keys.
        assert_eq!(
            encode_key_to_pty("home", None, false, false, false, false, false),
            Some(b"\x1b[H".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("end", None, false, false, false, false, false),
            Some(b"\x1b[F".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("home", None, false, false, false, false, true),
            Some(b"\x1bOH".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("end", None, false, false, false, false, true),
            Some(b"\x1bOF".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("insert", None, false, false, false, false, false),
            Some(b"\x1b[2~".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("delete", None, false, false, false, false, false),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("pageup", None, false, false, false, false, false),
            Some(b"\x1b[5~".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("pagedown", None, false, false, false, false, false),
            Some(b"\x1b[6~".to_vec())
        );

        // Function keys F1..F12.
        let fn_cases: &[(&str, &[u8])] = &[
            ("f1", b"\x1bOP"),
            ("f2", b"\x1bOQ"),
            ("f3", b"\x1bOR"),
            ("f4", b"\x1bOS"),
            ("f5", b"\x1b[15~"),
            ("f6", b"\x1b[17~"),
            ("f7", b"\x1b[18~"),
            ("f8", b"\x1b[19~"),
            ("f9", b"\x1b[20~"),
            ("f10", b"\x1b[21~"),
            ("f11", b"\x1b[23~"),
            ("f12", b"\x1b[24~"),
        ];
        for (k, expected) in fn_cases {
            assert_eq!(
                encode_key_to_pty(k, None, false, false, false, false, false),
                Some(expected.to_vec()),
                "function key {k}"
            );
        }

        // Shift+Tab -> backtab CSI Z.
        assert_eq!(
            encode_key_to_pty("tab", None, false, false, true, false, false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("tab", None, false, false, false, false, false),
            Some(b"\t".to_vec())
        );

        // Alt+<key> ESC-prefixed Meta sequences (including macOS non-ASCII Option key_char fallback).
        assert_eq!(
            encode_key_to_pty("b", None, false, true, false, false, false),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("f", Some("ƒ"), false, true, false, false, false),
            Some(b"\x1bf".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("b", None, false, true, true, false, false),
            Some(b"\x1bB".to_vec())
        );
        assert_eq!(
            encode_key_to_pty("backspace", None, false, true, false, false, false),
            Some(b"\x1b\x7f".to_vec())
        );
    }

    #[test]
    fn encode_paste_to_pty_handles_bracketed_paste_and_sanitizes_markers() {
        assert_eq!(encode_paste_to_pty("hello\nworld", false), b"hello\nworld");
        assert_eq!(
            encode_paste_to_pty("hello\nworld", true),
            b"\x1b[200~hello\nworld\x1b[201~"
        );
        // Embedded ESC[201~ and nested crafted markers are stripped before wrapping.
        assert_eq!(
            encode_paste_to_pty("safe\x1b[201~evil", true),
            b"\x1b[200~safeevil\x1b[201~"
        );
        assert_eq!(
            encode_paste_to_pty("a\x1b[20\x1b[201~1~b", true),
            b"\x1b[200~ab\x1b[201~"
        );
    }

    #[test]
    fn encode_sgr_mouse_emits_valid_sgr_1006_sequences() {
        // Left/middle/right press and release.
        assert_eq!(
            encode_sgr_mouse_button(MouseButton::Left, true, 12, 5, false, false),
            Some(b"\x1b[<0;12;5M".to_vec())
        );
        assert_eq!(
            encode_sgr_mouse_button(MouseButton::Left, false, 12, 5, false, false),
            Some(b"\x1b[<0;12;5m".to_vec())
        );
        assert_eq!(
            encode_sgr_mouse_button(MouseButton::Middle, true, 3, 4, false, false),
            Some(b"\x1b[<1;3;4M".to_vec())
        );
        assert_eq!(
            encode_sgr_mouse_button(MouseButton::Right, true, 8, 9, true, true),
            Some(b"\x1b[<26;8;9M".to_vec())
        );

        // Drag and any-event motion.
        assert_eq!(
            encode_sgr_mouse_motion(Some(MouseButton::Left), 20, 10, false, false),
            b"\x1b[<32;20;10M"
        );
        assert_eq!(
            encode_sgr_mouse_motion(None, 20, 10, false, false),
            b"\x1b[<35;20;10M"
        );

        // Wheel up and down.
        assert_eq!(
            encode_sgr_mouse_wheel(true, 15, 7, false, false),
            b"\x1b[<64;15;7M"
        );
        assert_eq!(
            encode_sgr_mouse_wheel(false, 15, 7, false, false),
            b"\x1b[<65;15;7M"
        );
    }

    #[test]
    fn bounds_to_grid_size_converts_pixels_and_rejects_degenerate_bounds() {
        assert_eq!(bounds_to_grid_size(640.0, 384.0, 8.0, 16.0), Some((24, 80)));
        // Fractional remainders floor cleanly to exact whole cells.
        assert_eq!(bounds_to_grid_size(647.9, 399.9, 8.0, 16.0), Some((24, 80)));
        assert_eq!(
            bounds_to_grid_size(800.0, 480.0, 8.0, 16.0),
            Some((30, 100))
        );
        // Fractional measured monospace cell sizes convert cleanly.
        assert_eq!(bounds_to_grid_size(624.0, 374.4, 7.8, 15.6), Some((24, 80)));
        // Degenerate or sub-cell bounds return None.
        assert_eq!(bounds_to_grid_size(0.0, 384.0, 8.0, 16.0), None);
        assert_eq!(bounds_to_grid_size(7.0, 384.0, 8.0, 16.0), None);
        assert_eq!(bounds_to_grid_size(640.0, 15.0, 8.0, 16.0), None);
        assert_eq!(bounds_to_grid_size(f32::NAN, 384.0, 8.0, 16.0), None);
        assert_eq!(bounds_to_grid_size(640.0, 384.0, 0.0, 16.0), None);
        assert_eq!(bounds_to_grid_size(640.0, 384.0, 8.0, f32::NAN), None);
    }

    #[test]
    fn per_cell_placement_coordinates_and_hit_testing_match_measured_fractional_metrics() {
        let mut pane = TerminalPaneState::new(4, 20, false, Some(200));
        pane.set_cell_metrics(7.8, 15.6);
        // Row 0: ASCII + wide CJK + combining mark + emoji ZWJ cluster + trailing ASCII.
        pane.feed("a世e\u{0301}🚀z".as_bytes());
        let snap = pane.styled_viewport_snapshot();
        let origin = point(px(10.0), px(20.0));
        let cell_w = pane.cell_width_px;
        let cell_h = pane.cell_height_px;

        let placements: Vec<(&str, usize, bool, f32, f32)> = snap.rows[0]
            .cells
            .iter()
            .map(|c| {
                let pt = cell_origin(origin, c.col, 0, cell_w, cell_h);
                (
                    c.text.as_str(),
                    c.col,
                    c.is_wide,
                    f32::from(pt.x),
                    f32::from(pt.y),
                )
            })
            .collect();

        assert_eq!(placements.len(), 5);
        assert_eq!(placements[0].0, "a");
        assert_eq!(placements[0].1, 0);
        assert!((placements[0].3 - 10.0).abs() < 1e-4);

        assert_eq!(placements[1].0, "世");
        assert_eq!(placements[1].1, 1);
        assert!(placements[1].2);
        assert!((placements[1].3 - (10.0 + 1.0 * cell_w)).abs() < 1e-4);

        // Combining mark starts at col 3 (after wide CJK occupying cols 1..3).
        assert_eq!(placements[2].0, "e\u{0301}");
        assert_eq!(placements[2].1, 3);
        assert!((placements[2].3 - (10.0 + 3.0 * cell_w)).abs() < 1e-4);

        // Emoji starts at col 4 (wide, occupying cols 4..6).
        assert_eq!(placements[3].0, "🚀");
        assert_eq!(placements[3].1, 4);
        assert!(placements[3].2);
        assert!((placements[3].3 - (10.0 + 4.0 * cell_w)).abs() < 1e-4);

        // 'z' locks to exact col 6 regardless of fallback emoji advance width.
        assert_eq!(placements[4].0, "z");
        assert_eq!(placements[4].1, 6);
        assert!((placements[4].3 - (10.0 + 6.0 * cell_w)).abs() < 1e-4);

        // Hit-testing round-trips every cell center back to its exact (row, col).
        for cell in &snap.rows[0].cells {
            let b = cell_bounds(origin, cell.col, 0, cell_w, cell_h);
            let center_x = f32::from(b.origin.x - origin.x) + cell_w * 0.5;
            let center_y = f32::from(b.origin.y - origin.y) + cell_h * 0.5;
            assert_eq!(
                pixel_offset_to_cell(center_x, center_y, cell_w, cell_h, 4, 20),
                (0, cell.col)
            );
        }
    }

    #[test]
    fn shaped_cell_cache_enforces_bound_and_invalidates_on_font_or_dpi_changes() {
        let style = CellStyle {
            fg: crate::terminal::DEFAULT_FG,
            bold: false,
            italic: false,
            dim: false,
            underline: false,
            undercurl: false,
            strikeout: false,
        };
        let mut cache: BoundedCellCache<u32> = BoundedCellCache::new(3);
        let f0 = FontId(1);
        assert!(!cache.sync_metrics(f0, 13.0, 1.0));

        // Insert 3 distinct cells -> 3 misses, 0 evictions.
        let mut built = 0u32;
        for glyph in ["a", "b", "c"] {
            let key = ShapedCellKey::new(glyph, style, f0, 13.0, 1.0);
            let _ = cache.get_or_insert_with(key, || {
                built += 1;
                built
            });
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.stats().misses, 3);
        assert_eq!(cache.stats().hits, 0);

        // Re-access "a" -> cache hit, refreshes clock bit.
        let key_a = ShapedCellKey::new("a", style, f0, 13.0, 1.0);
        assert_eq!(*cache.get_or_insert_with(key_a, || 999), 1);
        assert_eq!(cache.stats().hits, 1);

        // Insert "d" -> cache remains bounded at capacity 3 with 1 eviction.
        let key_d = ShapedCellKey::new("d", style, f0, 13.0, 1.0);
        let _ = cache.get_or_insert_with(key_d, || 4);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.stats().evictions, 1);

        // DPI scale factor change invalidates all cached entries.
        assert!(cache.sync_metrics(f0, 13.0, 2.0));
        assert!(cache.is_empty());
        assert_eq!(cache.stats().invalidations, 1);

        // Re-insert one entry, then change font size -> invalidates again.
        let key_x = ShapedCellKey::new("x", style, f0, 13.0, 2.0);
        let _ = cache.get_or_insert_with(key_x, || 10);
        assert_eq!(cache.len(), 1);
        assert!(cache.sync_metrics(f0, 15.0, 2.0));
        assert!(cache.is_empty());
        assert_eq!(cache.stats().invalidations, 2);

        // Re-insert one entry, then change font_id -> invalidates again.
        let key_y = ShapedCellKey::new("y", style, f0, 15.0, 2.0);
        let _ = cache.get_or_insert_with(key_y, || 11);
        assert!(cache.sync_metrics(FontId(2), 15.0, 2.0));
        assert!(cache.is_empty());
        assert_eq!(cache.stats().invalidations, 3);
    }

    #[test]
    fn headless_gpui_text_system_measures_monospace_metrics_and_shapes_cached_cells() {
        let platform = gpui_platform::current_platform(true);
        let text_system = TextSystem::new(platform.text_system());
        let cfg = TerminalFontConfig::default();
        let base_font = cfg.to_gpui_font();
        let font_size = px(cfg.font_size_px);

        let m1 = measure_monospace_cell_metrics_from_text_system(
            &text_system,
            &base_font,
            font_size,
            1.0,
        );
        assert!(m1.cell_width_px.is_finite() && m1.cell_width_px > 1.0);
        assert!(m1.cell_height_px.is_finite() && m1.cell_height_px >= cfg.font_size_px);

        // Increasing font size produces strictly larger measured cell metrics.
        let m2 = measure_monospace_cell_metrics_from_text_system(
            &text_system,
            &base_font,
            px(cfg.font_size_px + 5.0),
            1.0,
        );
        assert!(m2.cell_width_px > m1.cell_width_px);
        assert!(m2.cell_height_px > m1.cell_height_px);
    }

    #[test]
    fn resize_controller_guards_identical_dimensions_and_debounces_rapid_drags() {
        let t0 = Instant::now();
        let mut ctrl = ResizeController::new(24, 80, Duration::from_millis(50));

        // Identical dimensions to initial size do not trigger grid or PTY resize.
        let d0 = ctrl.on_bounds(24, 80, t0);
        assert_eq!(
            d0,
            ResizeDecision {
                resize_grid: false,
                notify_pty: None,
                schedule_flush: false,
            }
        );

        // First real dimension change resizes grid and forwards to PTY immediately (leading edge).
        let d1 = ctrl.on_bounds(30, 100, t0 + Duration::from_millis(10));
        assert_eq!(
            d1,
            ResizeDecision {
                resize_grid: true,
                notify_pty: Some((30, 100)),
                schedule_flush: false,
            }
        );

        // Repeating 30x100 is a complete no-op.
        let d2 = ctrl.on_bounds(30, 100, t0 + Duration::from_millis(20));
        assert_eq!(
            d2,
            ResizeDecision {
                resize_grid: false,
                notify_pty: None,
                schedule_flush: false,
            }
        );

        // Rapid drag 15ms later updates local grid immediately but buffers PTY notify.
        let d3 = ctrl.on_bounds(32, 110, t0 + Duration::from_millis(25));
        assert_eq!(
            d3,
            ResizeDecision {
                resize_grid: true,
                notify_pty: None,
                schedule_flush: true,
            }
        );

        // Another rapid drag 10ms later overwrites buffered PTY target.
        let d4 = ctrl.on_bounds(35, 120, t0 + Duration::from_millis(35));
        assert_eq!(
            d4,
            ResizeDecision {
                resize_grid: true,
                notify_pty: None,
                schedule_flush: true,
            }
        );

        // Flushing before debounce elapses does nothing.
        assert_eq!(ctrl.flush_pending(t0 + Duration::from_millis(50)), None);

        // Flushing once debounce elapses emits only the latest settled size (35, 120).
        assert_eq!(
            ctrl.flush_pending(t0 + Duration::from_millis(65)),
            Some((35, 120))
        );
        // Subsequent flush has nothing pending.
        assert_eq!(ctrl.flush_pending(t0 + Duration::from_millis(120)), None);
    }

    #[test]
    fn repaint_signal_coalesces_and_wakes_across_threads() {
        use std::sync::atomic::AtomicUsize;
        use std::task::{RawWaker, RawWakerVTable};

        static WAKES: AtomicUsize = AtomicUsize::new(0);
        fn clone_waker(_: *const ()) -> RawWaker {
            RawWaker::new(std::ptr::null(), &VTABLE)
        }
        fn wake(_: *const ()) {
            WAKES.fetch_add(1, Ordering::SeqCst);
        }
        fn drop_waker(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_waker, wake, wake, drop_waker);

        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = TaskContext::from_waker(&waker);

        let signal = RepaintSignal::new();
        // Multiple notifications coalesce into a single Ready(true).
        signal.notify();
        signal.notify();
        let mut fut = signal.wait();
        assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(true));

        // Next poll is Pending until another thread notifies.
        let mut fut2 = signal.wait();
        assert_eq!(Pin::new(&mut fut2).poll(&mut cx), Poll::Pending);

        let wakes_before = WAKES.load(Ordering::SeqCst);
        let bg = Arc::clone(&signal);
        std::thread::spawn(move || bg.notify()).join().unwrap();
        assert!(WAKES.load(Ordering::SeqCst) > wakes_before);
        assert_eq!(Pin::new(&mut fut2).poll(&mut cx), Poll::Ready(true));

        // Closing resolves wait() to false.
        signal.close();
        let mut fut3 = signal.wait();
        assert_eq!(Pin::new(&mut fut3).poll(&mut cx), Poll::Ready(false));
    }

    #[test]
    fn route_ime_commit_targets_find_bar_when_open_and_pty_when_closed() {
        let mut state = TerminalPaneState::new(10, 40, false, Some(100));
        state.feed(b"hello \xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e world\r\n");

        // Closed Find Bar: committed IME text goes straight to PTY and clears preedit.
        state.ime.set_marked("nihon", None);
        assert_eq!(
            route_ime_commit(&mut state, "日本語"),
            ImeCommitAction::WriteToPty("日本語".as_bytes().to_vec())
        );
        assert!(state.ime.preedit.is_empty());
        assert!(state.find_bar.query.is_empty());

        // Open Find Bar: committed IME text strips \r/\n, appends to query, reruns search,
        // and never writes to PTY.
        state.find_bar.open();
        state.ime.set_marked("nihongo", None);
        assert_eq!(
            route_ime_commit(&mut state, "日本\r\n語"),
            ImeCommitAction::AppendedToFindBar
        );
        assert!(state.ime.preedit.is_empty());
        assert_eq!(state.find_bar.query, "日本語");
        assert_eq!(state.find_bar.matches.len(), 1);

        // Empty commit is a no-op.
        assert_eq!(route_ime_commit(&mut state, ""), ImeCommitAction::None);
    }

    #[test]
    fn dispatch_key_down_blocks_keys_during_ime_preedit() {
        let mut state = TerminalPaneState::new(10, 40, false, Some(100));
        state.ime.set_marked("かんじ", None);

        for (key, key_char, mods) in [
            ("enter", None, KeyModifiersSnapshot::default()),
            ("escape", None, KeyModifiersSnapshot::default()),
            ("backspace", None, KeyModifiersSnapshot::default()),
            ("down", None, KeyModifiersSnapshot::default()),
            (
                "c",
                None,
                KeyModifiersSnapshot {
                    control: true,
                    ..Default::default()
                },
            ),
            ("a", Some("a"), KeyModifiersSnapshot::default()),
        ] {
            assert_eq!(
                dispatch_key_down(&mut state, key, key_char, mods),
                KeyDispatchAction::Consumed { notify: false },
                "key {key} should be suppressed while IME preedit is active"
            );
        }

        // Clearing preedit restores normal PTY dispatch.
        state.ime.commit("漢字");
        assert_eq!(
            dispatch_key_down(&mut state, "enter", None, KeyModifiersSnapshot::default()),
            KeyDispatchAction::WriteToPty(b"\r".to_vec())
        );
    }

    #[test]
    fn dispatch_key_down_traps_unhandled_keys_and_toggles_case_in_find_bar() {
        let mut state = TerminalPaneState::new(10, 40, false, Some(100));
        state.feed(b"Alpha alpha ALPHA\r\n");
        state.find_bar.open();
        state.find_bar.set_query("Alpha");
        state.run_search();
        assert!(!state.find_bar.case_sensitive);
        assert_eq!(state.find_bar.matches.len(), 3);

        // Arrows, Tab, Delete, and Ctrl+C stay trapped and never leak to PTY.
        for (key, mods) in [
            ("up", KeyModifiersSnapshot::default()),
            ("down", KeyModifiersSnapshot::default()),
            ("left", KeyModifiersSnapshot::default()),
            ("right", KeyModifiersSnapshot::default()),
            ("tab", KeyModifiersSnapshot::default()),
            ("delete", KeyModifiersSnapshot::default()),
            (
                "c",
                KeyModifiersSnapshot {
                    control: true,
                    ..Default::default()
                },
            ),
        ] {
            assert_eq!(
                dispatch_key_down(&mut state, key, None, mods),
                KeyDispatchAction::Consumed { notify: false },
                "key {key} must not leak to PTY while Find Bar is open"
            );
        }

        // Alt+C (including macOS Option+C non-ASCII key_char) toggles case sensitivity
        // and reruns search without mutating the query.
        let alt_mods = KeyModifiersSnapshot {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            dispatch_key_down(&mut state, "c", Some("ç"), alt_mods),
            KeyDispatchAction::Consumed { notify: true }
        );
        assert!(state.find_bar.case_sensitive);
        assert_eq!(state.find_bar.query, "Alpha");
        assert_eq!(state.find_bar.matches.len(), 1);

        // Toggling again via helper restores case-insensitive matches.
        toggle_find_case_sensitive(&mut state);
        assert!(!state.find_bar.case_sensitive);
        assert_eq!(state.find_bar.matches.len(), 3);

        // Cmd+F closes the Find Bar cleanly.
        assert_eq!(
            dispatch_key_down(
                &mut state,
                "f",
                Some("f"),
                KeyModifiersSnapshot {
                    platform: true,
                    ..Default::default()
                }
            ),
            KeyDispatchAction::Consumed { notify: true }
        );
        assert!(!state.find_bar.open);

        // Ctrl+Shift+F re-opens and closes the Find Bar cleanly.
        let ctrl_shift = KeyModifiersSnapshot {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            dispatch_key_down(&mut state, "f", None, ctrl_shift),
            KeyDispatchAction::Consumed { notify: true }
        );
        assert!(state.find_bar.open);
        assert_eq!(
            dispatch_key_down(&mut state, "f", None, ctrl_shift),
            KeyDispatchAction::Consumed { notify: true }
        );
        assert!(!state.find_bar.open);
    }

    #[test]
    fn pending_drag_requires_cell_change_or_four_pixel_threshold() {
        let anchor = GridPoint { line: 2, col: 5 };
        // Sub-threshold jitter within the same cell does not promote.
        assert!(!should_promote_pending_drag(
            anchor, 40.0, 32.0, anchor, 42.0, 34.0
        ));
        assert!(!should_promote_pending_drag(
            anchor, 40.0, 32.0, anchor, 43.9, 32.0
        ));
        // Reaching 4px Euclidean distance within the same cell promotes.
        assert!(should_promote_pending_drag(
            anchor, 40.0, 32.0, anchor, 44.0, 32.0
        ));
        assert!(should_promote_pending_drag(
            anchor, 40.0, 32.0, anchor, 43.0, 35.0
        ));
        // Crossing into an adjacent cell promotes even under 4px travel.
        let next_cell = GridPoint { line: 2, col: 6 };
        assert!(should_promote_pending_drag(
            anchor, 47.5, 32.0, next_cell, 48.5, 32.0
        ));
    }

    #[test]
    fn edge_drag_scroll_delta_clamps_and_skips_alt_screen() {
        // Inside viewport -> no scroll.
        assert_eq!(edge_drag_scroll_delta(100.0, 20.0, 320.0, 16.0, false), 0);
        assert_eq!(edge_drag_scroll_delta(20.0, 20.0, 320.0, 16.0, false), 0);
        assert_eq!(edge_drag_scroll_delta(340.0, 20.0, 320.0, 16.0, false), 0);

        // Above top edge -> positive scroll up into history, clamped to max step.
        assert_eq!(edge_drag_scroll_delta(19.0, 20.0, 320.0, 16.0, false), 1);
        assert_eq!(edge_drag_scroll_delta(-10.0, 20.0, 320.0, 16.0, false), 2);
        assert_eq!(
            edge_drag_scroll_delta(-200.0, 20.0, 320.0, 16.0, false),
            EDGE_DRAG_SCROLL_MAX_LINES
        );

        // Below bottom edge -> negative scroll down toward live output, clamped.
        assert_eq!(edge_drag_scroll_delta(341.0, 20.0, 320.0, 16.0, false), -1);
        assert_eq!(edge_drag_scroll_delta(370.0, 20.0, 320.0, 16.0, false), -2);
        assert_eq!(
            edge_drag_scroll_delta(600.0, 20.0, 320.0, 16.0, false),
            -EDGE_DRAG_SCROLL_MAX_LINES
        );

        // Alternate screen never auto-scrolls.
        assert_eq!(edge_drag_scroll_delta(-50.0, 20.0, 320.0, 16.0, true), 0);
        assert_eq!(edge_drag_scroll_delta(500.0, 20.0, 320.0, 16.0, true), 0);

        // Degenerate bounds never auto-scroll.
        assert_eq!(edge_drag_scroll_delta(-10.0, 0.0, 0.0, 16.0, false), 0);
        assert_eq!(
            edge_drag_scroll_delta(f32::NAN, 20.0, 320.0, 16.0, false),
            0
        );
    }

    #[test]
    fn ligature_run_grouping_coalesces_same_style_operators_and_locks_wide_columns() {
        let mut pane = TerminalPaneState::new(4, 40, false, Some(200));
        pane.feed("=> != -> === 👨‍👩‍👧‍👦 => 世 !=\x1b[32m->\x1b[0m".as_bytes());
        let snap = pane.styled_viewport_snapshot();
        let cells = &snap.rows[0].cells;

        // With ligatures disabled (default), every cell is shaped in isolation.
        let off_runs = group_row_shaping_runs(cells, false);
        assert_eq!(off_runs.len(), cells.len());
        assert!(off_runs.iter().all(|r| r.text == "👨‍👩‍👧‍👦" || r.col_len <= 2));

        // With ligatures enabled, contiguous same-style ASCII operator runs are grouped
        // while wide ZWJ emoji, CJK, spaces, and style changes anchor exact start columns.
        let on_runs = group_row_shaping_runs(cells, true);
        let summary: Vec<(usize, usize, &str, bool)> = on_runs
            .iter()
            .map(|r| (r.start_col, r.col_len, r.text.as_str(), r.is_wide))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, 2, "=>", false),
                (3, 2, "!=", false),
                (6, 2, "->", false),
                (9, 3, "===", false),
                (13, 2, "👨‍👩‍👧‍👦", true),
                (16, 2, "=>", false),
                (19, 2, "世", true),
                (22, 2, "!=", false),
                (24, 2, "->", false),
            ]
        );

        // Verify OpenType `calt` and `liga` features on build_cell_text_run_with_ligatures.
        let font_off = TerminalFontConfig::default();
        assert!(!font_off.ligatures);
        let run_off = build_cell_text_run(&font_off.to_gpui_font(), cells[0].style, 2);
        assert_eq!(run_off.font.features.is_calt_enabled(), Some(false));

        let font_on = TerminalFontConfig::default().with_ligatures(true);
        let run_on = build_cell_text_run(&font_on.to_gpui_font(), cells[0].style, 2);
        assert_eq!(run_on.font.features.is_calt_enabled(), Some(true));
        assert!(run_on
            .font
            .features
            .tag_value_list()
            .iter()
            .any(|(tag, val)| tag == "liga" && *val == 1));
    }

    #[test]
    fn row_shaping_packs_multicolor_ascii_row_into_single_paint_call() {
        let platform = gpui_platform::current_platform(true);
        let text_system = Arc::new(TextSystem::new(platform.text_system()));
        let window_text_system = WindowTextSystem::new(text_system);
        let font_cfg = TerminalFontConfig::default();
        let base_font = font_cfg.to_gpui_font();
        let font_size = px(font_cfg.font_size_px);
        let metrics =
            measure_monospace_cell_metrics(&window_text_system, &base_font, font_size, 1.0);

        let mut pane = TerminalPaneState::new(4, 80, false, Some(200));
        // Pure-ASCII row with multiple ANSI colors, bold, underline, and interior spaces.
        pane.feed(
            b"\x1b[31mRED\x1b[0m  \x1b[1;32mGREEN\x1b[0m  \x1b[4;34mBLUE\x1b[0m  \x1b[38;2;255;128;0mRGB\x1b[0m",
        );
        let snap = pane.cached_viewport_snapshot();
        let row = &snap.rows[0];

        let plan = build_row_shaping_plan(&row.cells);
        assert_eq!(
            plan.len(),
            1,
            "pure-ASCII multi-color row must pack into 1 segment"
        );
        assert!(plan[0].is_ascii_only);
        assert_eq!(plan[0].start_col, 0);
        assert_eq!(plan[0].text, "RED  GREEN  BLUE  RGB");
        // Verify blank spaces after underlined "BLUE" do NOT inherit underline.
        let total_run_bytes: usize = plan[0].runs.iter().map(|(len, _)| *len).sum();
        assert_eq!(total_run_bytes, plan[0].text.len());
        let mut offset = 0usize;
        for (len, style) in &plan[0].runs {
            let slice = &plan[0].text[offset..offset + *len];
            if slice.trim().is_empty() {
                assert!(
                    !style.underline && !style.strikeout,
                    "blank gap '{slice}' must not inherit text decoration"
                );
            }
            offset += *len;
        }

        let shaped_row = shape_terminal_row(
            &window_text_system,
            &base_font,
            font_size,
            metrics.cell_width_px,
            &row.cells,
            false,
        );
        assert_eq!(
            shaped_row.paint_call_count(),
            1,
            "pure-ASCII multi-color row must submit exactly 1 ShapedLine::paint() call"
        );
    }

    #[test]
    fn row_cache_reuses_unchanged_rows_with_zero_reshaping_and_invalidates_cleanly() {
        let platform = gpui_platform::current_platform(true);
        let text_system = Arc::new(TextSystem::new(platform.text_system()));
        let window_text_system = WindowTextSystem::new(text_system);
        let font_cfg = TerminalFontConfig::default();
        let base_font = font_cfg.to_gpui_font();
        let font_size = px(font_cfg.font_size_px);
        let metrics =
            measure_monospace_cell_metrics(&window_text_system, &base_font, font_size, 1.0);

        let mut pane = TerminalPaneState::new(8, 60, false, Some(200));
        for r in 0..8 {
            pane.feed(
                format!("\x1b[{};1H\x1b[32mline-{r:02}\x1b[0m static content", r + 1).as_bytes(),
            );
        }

        let mut cache = ShapedRowCache::new(64);
        cache.sync_metrics(
            metrics.font_id,
            metrics.font_size_px,
            metrics.scale_factor,
            false,
        );

        // Frame 1 (cold): shapes all 8 rows once.
        let mut shape_calls = 0usize;
        let snap1 = pane.cached_viewport_snapshot();
        for row in &snap1.rows {
            let key = ShapedRowKey::new(
                row.content_hash,
                metrics.font_id,
                metrics.font_size_px,
                metrics.scale_factor,
                false,
            );
            let _ = cache.get_or_insert_with(key, || {
                shape_calls += 1;
                shape_terminal_row(
                    &window_text_system,
                    &base_font,
                    font_size,
                    metrics.cell_width_px,
                    &row.cells,
                    false,
                )
            });
        }
        assert_eq!(shape_calls, 8);
        assert_eq!(cache.stats().misses, 8);
        assert_eq!(cache.stats().hits, 0);

        // Frame 2 (unchanged): zero shape_line() calls, 100% cache hits.
        let snap2 = pane.cached_viewport_snapshot();
        assert_eq!(snap2.dirty_row_count, 0);
        for row in &snap2.rows {
            let key = ShapedRowKey::new(
                row.content_hash,
                metrics.font_id,
                metrics.font_size_px,
                metrics.scale_factor,
                false,
            );
            let _ = cache.get_or_insert_with(key, || {
                shape_calls += 1;
                shape_terminal_row(
                    &window_text_system,
                    &base_font,
                    font_size,
                    metrics.cell_width_px,
                    &row.cells,
                    false,
                )
            });
        }
        assert_eq!(
            shape_calls, 8,
            "unchanged frame must perform zero re-shaping"
        );
        assert_eq!(cache.stats().hits, 8);

        // Frame 3 (incremental update to bottom row only): only 1 shape_line() call.
        pane.feed(b"\x1b[8;1H\x1b[33mline-07\x1b[0m progress 42%");
        let snap3 = pane.cached_viewport_snapshot();
        assert_eq!(snap3.dirty_row_count, 1);
        for row in &snap3.rows {
            let key = ShapedRowKey::new(
                row.content_hash,
                metrics.font_id,
                metrics.font_size_px,
                metrics.scale_factor,
                false,
            );
            let _ = cache.get_or_insert_with(key, || {
                shape_calls += 1;
                shape_terminal_row(
                    &window_text_system,
                    &base_font,
                    font_size,
                    metrics.cell_width_px,
                    &row.cells,
                    false,
                )
            });
        }
        assert_eq!(shape_calls, 9, "only the single dirty row should re-shape");
        assert_eq!(cache.stats().hits, 15);

        // Invalidation checks: ligature toggle, DPI scale, font size, font ID.
        assert!(cache.sync_metrics(
            metrics.font_id,
            metrics.font_size_px,
            metrics.scale_factor,
            true
        ));
        assert!(cache.is_empty());
        assert_eq!(cache.stats().invalidations, 1);

        assert!(cache.sync_metrics(metrics.font_id, metrics.font_size_px, 2.0, true));
        assert_eq!(cache.stats().invalidations, 2);

        assert!(cache.sync_metrics(metrics.font_id, metrics.font_size_px + 2.0, 2.0, true));
        assert_eq!(cache.stats().invalidations, 3);

        assert!(cache.sync_metrics(
            FontId(metrics.font_id.0 + 1),
            metrics.font_size_px + 2.0,
            2.0,
            true
        ));
        assert_eq!(cache.stats().invalidations, 4);
    }

    #[test]
    fn mixed_ascii_cjk_zwj_emoji_and_combining_marks_maintain_column_alignment() {
        let platform = gpui_platform::current_platform(true);
        let text_system = Arc::new(TextSystem::new(platform.text_system()));
        let window_text_system = WindowTextSystem::new(text_system);
        let font_cfg = TerminalFontConfig::default();
        let base_font = font_cfg.to_gpui_font();
        let font_size = px(font_cfg.font_size_px);
        let metrics =
            measure_monospace_cell_metrics(&window_text_system, &base_font, font_size, 1.0);
        let cell_w = metrics.cell_width_px;
        let cell_h = metrics.cell_height_px;
        let origin = point(px(12.0), px(24.0));

        let mut pane = TerminalPaneState::new(4, 60, false, Some(200));
        // Enable Mode 2027 grapheme clustering for ZWJ emoji parity.
        pane.feed(b"\x1b[?2027h");
        pane.feed("abc 世 def 👨‍👩‍👧‍👦 ghi e\u{0301} jkl".as_bytes());
        let snap = pane.cached_viewport_snapshot();
        let row = &snap.rows[0];

        let shaped_row = shape_terminal_row(
            &window_text_system,
            &base_font,
            font_size,
            cell_w,
            &row.cells,
            false,
        );

        // Verify exact column anchors for every segment:
        // "abc" (col 0..3), "世" (col 4..6), "def" (col 7..10),
        // "👨‍👩‍👧‍👦" (col 11..13), "ghi" (col 14..17), "e\u{0301}" (col 18..19), "jkl" (col 20..23)
        let anchors: Vec<(usize, usize)> = shaped_row
            .segments
            .iter()
            .map(|s| (s.start_col, s.col_len))
            .collect();
        assert_eq!(
            anchors,
            vec![(0, 3), (4, 2), (7, 3), (11, 2), (14, 3), (18, 1), (20, 3)]
        );

        // Every ASCII segment's origin matches cell_origin() and its advance width matches col_len * cell_w.
        for seg in &shaped_row.segments {
            let seg_origin = cell_origin(origin, seg.start_col, 0, cell_w, cell_h);
            assert!(
                (f32::from(seg_origin.x) - (12.0 + seg.start_col as f32 * cell_w)).abs() < 1e-4
            );
            if seg.col_len == 3 {
                let expected_w = seg.col_len as f32 * cell_w;
                let actual_w = f32::from(seg.shaped.width());
                assert!(
                    (actual_w - expected_w).abs() <= (cell_w * 0.45).max(1.0),
                    "ASCII segment at col {} drifted: actual={actual_w:.3}px expected={expected_w:.3}px",
                    seg.start_col
                );
            }
        }
    }
}
