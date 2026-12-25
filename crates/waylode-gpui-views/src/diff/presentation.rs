// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs `presentation.rn`, the Rune script that words and colours a diff.
//!
//! The script is compiled into the binary and has no I/O. Calls are capped in
//! instructions and memory, so a mistake in it is an error on screen rather
//! than a frozen window. Rune's budget does not reach a closure that a native
//! function calls, so no module offering such a function is installed.
//! Everything is read once per diff; painting a row never enters the script.

use std::fmt;
use std::sync::Arc;

use rune::alloc::fmt::TryWrite;
use rune::alloc::limit;
use rune::runtime::{
    budget, Formatter, GuardedArgs, Object, Protocol, RuntimeContext, Unit, VmResult,
};
use rune::{Context, Diagnostics, FromValue, Module, Source, Sources, Vm};

use super::outline::{DiffFileSection, DiffOutline};
use super::row_model::Tone;

const SCRIPT: &str = include_str!("presentation.rn");
const INSTRUCTION_BUDGET: usize = 20_000;
const MEMORY_BUDGET: usize = 1024 * 1024;

/// Why the script could not be used, in words fit for the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentationError(String);

impl PresentationError {
    fn new(what: &str, detail: impl fmt::Display) -> Self {
        Self(format!("Diff presentation script: {what}: {detail}"))
    }
}

impl fmt::Display for PresentationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PresentationError {}

type Result<T> = std::result::Result<T, PresentationError>;

/// How one tone is drawn. Colours are `0xRRGGBB`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToneStyle {
    pub background: u32,
    pub text: u32,
    /// Behind the words that changed.
    pub word: u32,
    /// In the minimap.
    pub mark: u32,
    pub marker: String,
    pub label: String,
}

/// Styles for every tone, read once.
#[derive(Debug, Clone)]
pub struct Palette([ToneStyle; 7]);

impl Palette {
    pub fn get(&self, tone: Tone) -> &ToneStyle {
        &self.0[tone as usize]
    }
}

/// Title and hint for a view with nothing to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptyCopy {
    pub title: String,
    pub hint: String,
}

/// The compiled script.
#[derive(Clone)]
pub struct Presentation {
    runtime: Arc<RuntimeContext>,
    unit: Arc<Unit>,
}

impl Presentation {
    /// Compiles the script shipped with this crate.
    pub fn load() -> Result<Self> {
        Self::compile(SCRIPT)
    }

    fn compile(source: &str) -> Result<Self> {
        let failed = |e: &dyn fmt::Display| PresentationError::new("cannot load", e);
        let context = minimal_context().map_err(|e| failed(&e))?;
        let mut sources = Sources::new();
        let source = Source::memory(source).map_err(|e| failed(&e))?;
        sources.insert(source).map_err(|e| failed(&e))?;
        let mut diagnostics = Diagnostics::new();
        let unit = rune::prepare(&mut sources)
            .with_context(&context)
            .with_diagnostics(&mut diagnostics)
            .build()
            .map_err(|e| {
                let detail: Vec<String> = diagnostics
                    .diagnostics()
                    .iter()
                    .map(|d| format!("{d:?}"))
                    .collect();
                failed(&format!("{e} {}", detail.join("; ")))
            })?;
        Ok(Self {
            runtime: Arc::new(context.runtime().map_err(|e| failed(&e))?),
            unit: Arc::new(unit),
        })
    }

    fn call<T: FromValue>(&self, name: &str, args: impl GuardedArgs) -> Result<T> {
        let run = || {
            let mut vm = Vm::new(self.runtime.clone(), self.unit.clone());
            let value = vm.call([name], args)?;
            rune::from_value::<T>(value).map_err(rune::runtime::VmError::from)
        };
        limit::with(MEMORY_BUDGET, || {
            budget::with(INSTRUCTION_BUDGET, run).call()
        })
        .call()
        .map_err(|e| PresentationError::new(name, e))
    }

    /// Styles for every tone.
    pub fn palette(&self) -> Result<Palette> {
        let style = |name: &str| {
            let object: Object = self.call("tone", (name,))?;
            Ok(ToneStyle {
                background: colour(&object, "background")?,
                text: colour(&object, "text")?,
                word: colour(&object, "word")?,
                mark: colour(&object, "mark")?,
                marker: field(&object, "marker")?,
                label: field(&object, "label")?,
            })
        };
        // In the order of `Tone`'s discriminants.
        Ok(Palette([
            style("none")?,
            style("context")?,
            style("add")?,
            style("del")?,
            style("hunk")?,
            style("file")?,
            style("mod")?,
        ]))
    }

    /// What the header calls this diff.
    pub fn title(&self, outline: &DiffOutline, fallback: &str) -> Result<String> {
        let first = outline.named().next().map_or("", |f| f.path.as_str());
        let named = outline.named().count() as u64;
        self.call("title", (named, first, outline.headerless, fallback))
    }

    /// `+42 −7`, or empty when no line changed.
    pub fn churn(&self, additions: u64, deletions: u64) -> Result<String> {
        self.call("churn", (additions, deletions))
    }

    /// Git's one-letter status for a section.
    pub fn section_status(&self, section: &DiffFileSection) -> Result<String> {
        self.call(
            "section_status",
            (section.created, section.deleted, section.old_path.is_some()),
        )
    }

    pub fn empty_copy(&self, is_merge: bool) -> Result<EmptyCopy> {
        let object: Object = self.call("empty_copy", (is_merge,))?;
        Ok(EmptyCopy {
            title: field(&object, "title")?,
            hint: field(&object, "hint")?,
        })
    }

    /// The notice above a diff that is not all here.
    pub fn cut_notice(&self, cut_by_viewer: bool, limit: usize) -> Result<String> {
        self.call("cut_notice", (cut_by_viewer, limit as u64))
    }
}

/// The language itself, plus strings inside templates.
///
/// Rune's stock `string` module would do for the second, but it also has
/// functions that take closures. So do `iter`, `option`, `result` and `vec`,
/// and installing any of them would let a script escape the budget.
fn minimal_context() -> std::result::Result<Context, rune::ContextError> {
    let mut strings = Module::with_crate("std")?;
    strings.ty::<rune::alloc::String>()?;
    strings.associated_function(
        &Protocol::DISPLAY_FMT,
        |this: &str, f: &mut Formatter| -> VmResult<()> { rune::vm_write!(f, "{this}") },
    )?;
    let mut context = Context::new();
    context.install(rune::modules::core::module()?)?;
    context.install(strings)?;
    Ok(context)
}

fn field<T: FromValue>(object: &Object, name: &str) -> Result<T> {
    let value = object
        .get(name)
        .ok_or_else(|| PresentationError::new(name, "missing"))?;
    rune::from_value(value.clone()).map_err(|e| PresentationError::new(name, e))
}

fn colour(object: &Object, name: &str) -> Result<u32> {
    let value: i64 = field(object, name)?;
    u32::try_from(value)
        .ok()
        .filter(|c| *c <= 0xff_ffff)
        .ok_or_else(|| PresentationError::new(name, format!("{value} is not 0xRRGGBB")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_script_answers_everything_the_view_asks() {
        let script = Presentation::load().expect("compile");
        let palette = script.palette().expect("palette");
        assert_eq!(palette.get(Tone::Add).marker, "+");
        assert_eq!(palette.get(Tone::Del).marker, "-");
        assert_eq!(palette.get(Tone::Mod).label, "Changed");
        assert_eq!(palette.get(Tone::Hunk).label, "Hunk");
        assert_eq!(palette.get(Tone::File).label, "File");
        assert!(script.empty_copy(false).is_ok() && script.empty_copy(true).is_ok());
        assert_eq!(
            script.cut_notice(true, 300_000).expect("notice"),
            "Diff exceeds 300,000 lines — showing the first 300,000."
        );
    }

    #[test]
    fn numbers_are_grouped_with_their_zeros() {
        let script = Presentation::load().expect("compile");
        let churn = |a, d| script.churn(a, d).expect("churn");
        assert_eq!(churn(0, 0), "");
        assert_eq!(churn(999, 1_000), "+999 −1,000");
        assert_eq!(churn(1_000_007, 12_034), "+1,000,007 −12,034");
    }

    #[test]
    fn a_script_that_never_ends_is_stopped() {
        let script = Presentation::compile("pub fn churn(a, d) { loop {} }").expect("compile");
        assert!(script.churn(1, 1).is_err());
    }

    #[test]
    fn a_script_that_eats_memory_is_stopped() {
        let source = r#"pub fn churn(a, d) { let s = "xxxxxxxx"; loop { s = `${s}${s}`; } }"#;
        let script = Presentation::compile(source).expect("compile");
        let error = script.churn(1, 1).expect_err("out of memory").to_string();
        assert!(error.to_lowercase().contains("alloc"), "{error}");
    }

    #[test]
    fn a_script_cannot_hide_a_loop_from_the_budget() {
        // Each of these runs forever, or overflows the native stack, when the
        // module it needs is installed.
        for body in [
            "Some(1).map(|x| loop {})",
            "(0..).iter().count()",
            "[1].iter().map(|x| loop {}).count()",
            "`a`.split(|c| loop {})",
        ] {
            let source = format!("pub fn churn(a, d) {{ {body}; ``}}");
            let outcome = Presentation::compile(&source).and_then(|script| script.churn(1, 1));
            assert!(outcome.is_err(), "{body}");
        }
    }

    #[test]
    fn endless_recursion_is_stopped() {
        let script =
            Presentation::compile("pub fn churn(a, d) { churn(a, d) + 1 }").expect("compile");
        assert!(script.churn(1, 1).is_err());
    }

    #[test]
    fn a_broken_script_and_a_bad_colour_are_errors() {
        assert!(Presentation::compile("pub fn title( {").is_err());
        let source = r#"pub fn tone(n) { #{ background: -1, text: 0, word: 0, mark: 0, marker: "", label: "" } }"#;
        let script = Presentation::compile(source).expect("compile");
        let error = script.palette().expect_err("bad colour").to_string();
        assert!(error.contains("background"), "{error}");
    }
}
