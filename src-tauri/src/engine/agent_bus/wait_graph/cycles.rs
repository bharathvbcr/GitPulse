// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cycles among agents that wait on each other. Nothing here reads a file, a clock or a process.
//!
//! A wait names whom it waits for, and only that agent can end it. An open ask and an open handoff
//! say who owes whom an answer, but hold nobody: whoever asked goes on with other work. So only
//! waits can make a deadlock, and every other cycle is one that may become one.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Why one agent needs another. In this order the first says most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Wait,
    Ask,
    Handoff,
}

impl Kind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::Ask => "ask",
            Self::Handoff => "handoff",
        }
    }
}

/// `from` needs something of `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Edge {
    pub from: String,
    pub to: String,
    pub kind: Kind,
    pub because: String,
    /// Whether this is a wait that runs right now.
    pub parked: bool,
    /// Edges of one agent with the same group are alternatives: any one of them releases it.
    pub any_of: Option<String>,
}

/// What is known of an agent besides its edges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Node {
    /// When its newest running wait began, and the id of that wait. `None` when it does not wait.
    pub parked: Option<(u64, String)>,
    /// Somebody who is no edge here could release it: one of the names it waits for is another
    /// host's, several agents' or nobody's, or the message that ends its wait is already there.
    pub way_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Step {
    pub peer: String,
    pub waits_on: String,
    pub because: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cycle {
    /// Everyone who is held, in order of name. May be more than `steps` names.
    pub agents: Vec<String>,
    /// A shortest way round. In a deadlock it starts at whoever began to wait last.
    pub steps: Vec<Step>,
    /// The newest wait among `agents`, in a deadlock.
    pub newest_wait: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Graph {
    pub nodes: BTreeMap<String, Node>,
    pub edges: BTreeSet<Edge>,
}

/// The agents of some of a graph's edges, by number, in order of name.
struct Index<'g> {
    names: Vec<&'g str>,
    next: Vec<Vec<usize>>,
}

impl Graph {
    fn index(&self, keep: impl Fn(&Edge) -> bool) -> Index<'_> {
        let kept: Vec<&Edge> = self.edges.iter().filter(|edge| keep(edge)).collect();
        let names: Vec<&str> = kept
            .iter()
            .flat_map(|edge| [edge.from.as_str(), edge.to.as_str()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let number: BTreeMap<&str, usize> =
            names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
        let mut next: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); names.len()];
        for edge in kept {
            next[number[edge.from.as_str()]].insert(number[edge.to.as_str()]);
        }
        Index {
            names,
            next: next
                .into_iter()
                .map(|to| to.into_iter().collect())
                .collect(),
        }
    }

    /// Agents that all wait right now, each only for others of them. Nobody else can release any.
    ///
    /// An agent with several waits counts as held only when every one of them is held, and so does
    /// a wait that any of several agents could end: one way out is enough to go on.
    pub(super) fn deadlocks(&self) -> Vec<Cycle> {
        let waits = self.index(|edge| edge.kind == Kind::Wait && edge.parked);
        let mut found = Vec::new();
        for held in waits.knots() {
            let inside: BTreeSet<usize> = held.iter().copied().collect();
            let mut newest: Option<(&(u64, String), usize)> = None;
            let all_held = held.iter().all(|&at| {
                let Some(node) = self.nodes.get(waits.names[at]) else {
                    return false;
                };
                let Some(parked) = node.parked.as_ref().filter(|_| !node.way_out) else {
                    return false;
                };
                newest = newest.max(Some((parked, at)));
                waits.next[at].iter().all(|to| inside.contains(to))
            });
            let Some(((_, wait_id), last)) = newest.filter(|_| all_held) else {
                continue;
            };
            found.push(Cycle {
                agents: waits.named(&held),
                steps: self.steps(&waits, &waits.round_trip(&inside, last)),
                newest_wait: Some(wait_id.clone()),
            });
        }
        found
    }

    /// The other cycles, those through an agent of a deadlock left out: they end with it.
    pub(super) fn potential(&self, deadlocks: &[Cycle]) -> Vec<Cycle> {
        let held: BTreeSet<&str> = deadlocks
            .iter()
            .flat_map(|cycle| cycle.agents.iter().map(String::as_str))
            .collect();
        let all = self.index(|edge| {
            !held.contains(edge.from.as_str())
                && !held.contains(edge.to.as_str())
                && (edge.from != edge.to || edge.kind == Kind::Wait)
        });
        let mut found = Vec::new();
        for knot in all.knots() {
            let inside: BTreeSet<usize> = knot.iter().copied().collect();
            let mut shortest: Vec<usize> = Vec::new();
            for &start in &knot {
                let trip = all.round_trip(&inside, start);
                if !trip.is_empty() && (shortest.is_empty() || trip.len() < shortest.len()) {
                    shortest = trip;
                }
            }
            found.push(Cycle {
                agents: all.named(&knot),
                steps: self.steps(&all, &shortest),
                newest_wait: None,
            });
        }
        found
    }

    fn steps(&self, index: &Index<'_>, trip: &[usize]) -> Vec<Step> {
        (0..trip.len())
            .filter_map(|i| {
                let from = index.names[trip[i]];
                let to = index.names[trip[(i + 1) % trip.len()]];
                // The first one is a running wait wherever there is one.
                let edge = self
                    .edges
                    .iter()
                    .filter(|edge| edge.from == from && edge.to == to)
                    .min_by_key(|edge| (!edge.parked, edge.kind))?;
                Some(Step {
                    peer: from.to_string(),
                    waits_on: to.to_string(),
                    because: edge.because.clone(),
                })
            })
            .collect()
    }
}

impl Index<'_> {
    fn named(&self, members: &[usize]) -> Vec<String> {
        members
            .iter()
            .map(|&at| self.names[at].to_string())
            .collect()
    }

    /// The groups in which everybody reaches everybody, those with a cycle only. Members and groups
    /// are in order of name.
    fn knots(&self) -> Vec<Vec<usize>> {
        let mut knots: Vec<Vec<usize>> = self
            .components()
            .into_iter()
            .filter(|group| group.len() > 1 || self.next[group[0]].contains(&group[0]))
            .collect();
        for knot in &mut knots {
            knot.sort_unstable();
        }
        knots.sort_unstable();
        knots
    }

    /// Strongly connected components (Tarjan), with a stack of its own: a long chain of agents must
    /// not overflow the thread's.
    fn components(&self) -> Vec<Vec<usize>> {
        const UNSEEN: usize = usize::MAX;
        let count = self.next.len();
        let mut order = vec![UNSEEN; count];
        let mut low = vec![0usize; count];
        let mut on_path = vec![false; count];
        let mut path: Vec<usize> = Vec::new();
        let mut seen = 0usize;
        let mut groups = Vec::new();
        for root in 0..count {
            if order[root] != UNSEEN {
                continue;
            }
            // An agent, and how many of its edges were followed.
            let mut calls: Vec<(usize, usize)> = vec![(root, 0)];
            while let Some((at, followed)) = calls.pop() {
                if followed == 0 {
                    order[at] = seen;
                    low[at] = seen;
                    seen += 1;
                    path.push(at);
                    on_path[at] = true;
                }
                if let Some(&to) = self.next[at].get(followed) {
                    calls.push((at, followed + 1));
                    if order[to] == UNSEEN {
                        calls.push((to, 0));
                    } else if on_path[to] {
                        low[at] = low[at].min(order[to]);
                    }
                    continue;
                }
                if low[at] == order[at] {
                    let mut group = Vec::new();
                    while let Some(member) = path.pop() {
                        on_path[member] = false;
                        group.push(member);
                        if member == at {
                            break;
                        }
                    }
                    groups.push(group);
                }
                if let Some(&(caller, _)) = calls.last() {
                    low[caller] = low[caller].min(low[at]);
                }
            }
        }
        groups
    }

    /// A shortest way from `start` back to itself through `inside`, `start` first and named once.
    /// Empty when there is none.
    fn round_trip(&self, inside: &BTreeSet<usize>, start: usize) -> Vec<usize> {
        let mut came_from: BTreeMap<usize, usize> = BTreeMap::new();
        let mut queue = VecDeque::from([start]);
        while let Some(at) = queue.pop_front() {
            for &to in self.next[at].iter().filter(|to| inside.contains(to)) {
                if to == start {
                    let mut trip = vec![at];
                    let mut back = at;
                    while let Some(&before) = came_from.get(&back) {
                        trip.push(before);
                        back = before;
                    }
                    trip.reverse();
                    return trip;
                }
                came_from.entry(to).or_insert_with(|| {
                    queue.push_back(to);
                    at
                });
            }
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(from: &str, to: &str, kind: Kind) -> Edge {
        Edge {
            from: from.into(),
            to: to.into(),
            kind,
            because: format!("{} of {to}", kind.as_str()),
            parked: kind == Kind::Wait,
            any_of: None,
        }
    }

    /// Waits `a>b`, begun in this order. `a>b|c` waits for whichever of the two answers.
    fn waiting(waits: &[&str]) -> Graph {
        let mut graph = Graph::default();
        for (i, wait) in waits.iter().enumerate() {
            let (from, targets) = wait.split_once('>').unwrap();
            graph.nodes.entry(from.into()).or_default().parked =
                Some((i as u64 + 1, format!("w{i}")));
            for to in targets.split('|') {
                let mut edge = edge(from, to, Kind::Wait);
                edge.any_of = targets.contains('|').then(|| format!("w{i}"));
                graph.edges.insert(edge);
            }
        }
        graph
    }

    fn route(cycle: &Cycle) -> String {
        let peers: Vec<&str> = cycle.steps.iter().map(|s| s.peer.as_str()).collect();
        for (i, step) in cycle.steps.iter().enumerate() {
            assert_eq!(step.waits_on, peers[(i + 1) % peers.len()], "{cycle:?}");
        }
        peers.join(">")
    }

    fn routes(cycles: &[Cycle]) -> Vec<String> {
        cycles.iter().map(route).collect()
    }

    #[test]
    fn two_agents_that_wait_on_each_other_are_a_deadlock_named_from_the_last_to_wait() {
        let found = waiting(&["a>b", "b>a"]).deadlocks();
        assert_eq!(routes(&found), ["b>a"]);
        assert_eq!(found[0].newest_wait.as_deref(), Some("w1"));
        assert_eq!(found[0].agents, ["a", "b"]);
    }

    #[test]
    fn three_agents_in_a_ring_are_one_deadlock_and_a_chain_is_none() {
        let ring = waiting(&["a>b", "b>c", "c>a"]);
        assert_eq!(routes(&ring.deadlocks()), ["c>a>b"]);
        assert!(ring.potential(&ring.deadlocks()).is_empty());
        let chain = waiting(&["a>b", "b>c"]);
        assert!(chain.deadlocks().is_empty() && chain.potential(&[]).is_empty());
    }

    #[test]
    fn somebody_outside_who_can_release_one_of_them_makes_it_potential() {
        let graph = waiting(&["a>b", "b>a|helper"]);
        assert!(graph.deadlocks().is_empty());
        assert_eq!(routes(&graph.potential(&[])), ["a>b"]);

        let mut graph = waiting(&["a>b", "b>a"]);
        graph.nodes.get_mut("a").unwrap().way_out = true;
        assert!(graph.deadlocks().is_empty());
        assert_eq!(graph.potential(&[]).len(), 1);
    }

    #[test]
    fn a_wait_for_any_of_several_is_held_only_when_all_of_them_are() {
        let all_inside = waiting(&["a>b|c", "b>a", "c>a"]);
        let found = all_inside.deadlocks();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].agents, ["a", "b", "c"]);
        assert_eq!(
            route(&found[0]),
            "c>a",
            "a shortest way through the last one"
        );
        // `c` is not waiting, so it may still answer.
        assert!(waiting(&["a>b|c", "b>a"]).deadlocks().is_empty());
    }

    #[test]
    fn a_group_that_waits_on_a_deadlock_is_not_part_of_it() {
        // `b` could be released by `c`, which is itself in a deadlock with `d`.
        let graph = waiting(&["a>b", "b>a|c", "c>d", "d>c"]);
        let found = graph.deadlocks();
        assert_eq!(routes(&found), ["d>c"]);
        assert_eq!(routes(&graph.potential(&found)), ["a>b"]);
    }

    #[test]
    fn an_agent_that_waits_for_itself_is_a_deadlock_of_one() {
        assert_eq!(routes(&waiting(&["a>a"]).deadlocks()), ["a"]);
    }

    #[test]
    fn asks_and_handoffs_alone_hold_nobody() {
        let mut graph = waiting(&["a>b"]);
        graph.edges.insert(edge("b", "a", Kind::Ask));
        graph.edges.insert(edge("b", "a", Kind::Handoff));
        graph.edges.insert(edge("b", "b", Kind::Ask));
        assert!(graph.deadlocks().is_empty());
        let potential = graph.potential(&[]);
        assert_eq!(routes(&potential), ["a>b"]);
        assert_eq!(potential[0].steps[1].because, "ask of a");
    }

    #[test]
    fn a_wait_that_ended_cannot_be_part_of_a_deadlock() {
        let mut graph = waiting(&["a>b"]);
        let mut ended = edge("b", "a", Kind::Wait);
        ended.parked = false;
        graph.edges.insert(ended);
        assert!(graph.deadlocks().is_empty());
        assert_eq!(graph.potential(&[]).len(), 1);
    }

    #[test]
    fn separate_cycles_come_in_order_of_name_however_they_were_added() {
        let one = waiting(&["x>y", "y>x", "a>b", "b>a"]);
        let other = waiting(&["b>a", "a>b", "y>x", "x>y"]);
        for graph in [one, other] {
            let agents: Vec<_> = graph.deadlocks().into_iter().map(|c| c.agents).collect();
            assert_eq!(agents, [["a", "b"], ["x", "y"]]);
        }
    }

    #[test]
    fn a_ring_of_thousands_needs_no_deep_stack() {
        let size = 20_000;
        let waits: Vec<String> = (0..size)
            .map(|i| format!("p{i:05}>p{:05}", (i + 1) % size))
            .collect();
        let waits: Vec<&str> = waits.iter().map(String::as_str).collect();
        let index_only = waiting(&waits);
        let index = index_only.index(|_| true);
        assert_eq!(index.knots().len(), 1);
        assert_eq!(index.knots()[0].len(), size);
    }
}
