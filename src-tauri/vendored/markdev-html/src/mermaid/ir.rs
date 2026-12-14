//! Typed intermediate representation (IR) for all six Mermaid diagram kinds.
//!
//! Separating parsing (syntax -> IR) from layout (IR -> static SVG) lets every
//! parser be unit-tested directly against structured semantics without coupling
//! assertions to pixel coordinates.

// ---------------------------------------------------------------------------
// Flowchart IR
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowDirection {
    Td,
    Bt,
    Lr,
    Rl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowNodeShape {
    Rect,
    Rounded,
    Stadium,
    Database,
    Circle,
    Diamond,
    Hexagon,
    Subroutine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowNode {
    pub id: String,
    pub label: String,
    pub shape: FlowNodeShape,
    pub subgraph: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowEdgeStyle {
    Solid,
    Dotted,
    Thick,
    Invisible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowArrowHead {
    None,
    Arrow,
    Circle,
    Cross,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowEndpoint {
    Node(usize),
    Subgraph(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowEdge {
    pub from: FlowEndpoint,
    pub to: FlowEndpoint,
    pub label: String,
    pub style: FlowEdgeStyle,
    pub head_start: FlowArrowHead,
    pub head_end: FlowArrowHead,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSubgraph {
    pub id: String,
    pub title: String,
    pub parent: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartIr {
    pub direction: FlowDirection,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    pub subgraphs: Vec<FlowSubgraph>,
}

// ---------------------------------------------------------------------------
// Sequence Diagram IR
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceParticipant {
    pub id: String,
    pub label: String,
    pub is_actor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SequenceArrowKind {
    Solid,
    Dashed,
    SolidCross,
    DashedCross,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SequenceStep {
    Message {
        from: usize,
        to: usize,
        label: String,
        kind: SequenceArrowKind,
        activate_target: bool,
        deactivate_source: bool,
    },
    Note {
        from: usize,
        to: usize,
        text: String,
    },
    BlockStart {
        kind: String,
        label: String,
    },
    BlockDivider {
        label: String,
    },
    BlockEnd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceIr {
    pub participants: Vec<SequenceParticipant>,
    pub steps: Vec<SequenceStep>,
}

// ---------------------------------------------------------------------------
// Class Diagram IR
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassDirection {
    Td,
    Bt,
    Lr,
    Rl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassDef {
    pub id: String,
    pub name: String,
    pub generics: Option<String>,
    pub annotation: Option<String>,
    pub fields: Vec<String>,
    pub methods: Vec<String>,
}

impl ClassDef {
    pub fn display_name(&self) -> String {
        match &self.generics {
            Some(g) if !g.is_empty() => format!("{}<{g}>", self.name),
            _ => self.name.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassRelKind {
    Inheritance,
    Realization,
    Composition,
    Aggregation,
    Association,
    Dependency,
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassRelation {
    pub from: usize,
    pub to: usize,
    pub kind: ClassRelKind,
    pub dashed: bool,
    pub marker_on_from: bool,
    pub marker_on_to: bool,
    pub from_cardinality: Option<String>,
    pub to_cardinality: Option<String>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassDiagramIr {
    pub direction: ClassDirection,
    pub classes: Vec<ClassDef>,
    pub relations: Vec<ClassRelation>,
}

// ---------------------------------------------------------------------------
// State Diagram IR
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateKind {
    Start,
    End,
    Normal,
    Composite,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateNode {
    pub id: String,
    pub label: String,
    pub kind: StateKind,
    pub parent: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateTransition {
    pub from: usize,
    pub to: usize,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDiagramIr {
    pub horizontal: bool,
    pub nodes: Vec<StateNode>,
    pub transitions: Vec<StateTransition>,
}

// ---------------------------------------------------------------------------
// ER Diagram IR
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErDirection {
    Td,
    Bt,
    Lr,
    Rl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErAttribute {
    pub ty: String,
    pub name: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErEntity {
    pub name: String,
    pub attrs: Vec<ErAttribute>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErCardinality {
    ExactlyOne,
    ZeroOrOne,
    OneOrMore,
    ZeroOrMore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErRelation {
    pub from: usize,
    pub to: usize,
    pub left: ErCardinality,
    pub right: ErCardinality,
    pub dashed: bool,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErDiagramIr {
    pub direction: ErDirection,
    pub entities: Vec<ErEntity>,
    pub relations: Vec<ErRelation>,
}

// ---------------------------------------------------------------------------
// Gantt Chart IR
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GanttTaskStatus {
    Normal,
    Done,
    Active,
    Crit,
    Milestone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GanttTask {
    pub id: Option<String>,
    pub name: String,
    pub section: String,
    pub status: GanttTaskStatus,
    pub start_day: i64,
    pub duration_days: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GanttExcludes {
    /// Excluded weekdays (`0 = Sunday .. 6 = Saturday`).
    pub weekdays: [bool; 7],
    /// Specific excluded civil day numbers.
    pub dates: Vec<i64>,
}

impl GanttExcludes {
    pub fn is_excluded(&self, day: i64) -> bool {
        // Howard Hinnant civil day 0 = 1970-01-01 (Thursday = 4).
        let weekday = (day + 4).rem_euclid(7) as usize;
        self.weekdays[weekday] || self.dates.contains(&day)
    }

    pub fn has_any(&self) -> bool {
        self.weekdays.iter().any(|&w| w) || !self.dates.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GanttIr {
    pub title: String,
    pub date_format: String,
    pub excludes: GanttExcludes,
    pub tasks: Vec<GanttTask>,
}
