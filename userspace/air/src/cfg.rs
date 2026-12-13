// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, lzhoang2801. All rights reserved.
// Adapted from lzhoang2801/NVDriver, src/userspace/nvair2nir/src/air_cfg_structurize.cpp.
// See docs/AIR-CFG-CACHE.md for the BSD-3-Clause conditions and disclaimer.

//! Control-flow planning for a structured NIR emitter. Block IDs index the input
//! slice. Only reachable blocks are emitted. A failed region build is discarded
//! in its entirety before building a program-counter dispatch loop.

#![forbid(unsafe_code)]

use crate::ir::{AirBlock, AirInstrKind};
use std::collections::{BTreeMap, BTreeSet};

pub type BlockId = usize;
pub type ValueId = u32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Terminator {
    Jump(BlockId),
    Branch {
        cond: ValueId,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    /// Case values are zero-extended bit patterns of the selector's width.
    Switch {
        selector: ValueId,
        default: BlockId,
        cases: Vec<(u64, BlockId)>,
    },
    Return(Option<ValueId>),
    Unreachable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CfgError {
    Empty,
    InvalidBlockId(BlockId),
    InvalidTerminator(BlockId),
    InvalidTarget { from: BlockId, to: BlockId },
    DuplicateCase(BlockId),
    InvalidPhi(BlockId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhiCopy {
    pub dst: ValueId,
    pub src: ValueId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Test {
    Value(ValueId),
    PcAtLeast(BlockId),
    Equal(ValueId, u64),
    UnsignedAtLeast(ValueId, u64),
}

pub type Region = Vec<Node>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    /// Emit the block body, excluding PHIs and its terminator.
    Block(BlockId),
    /// Read all sources before writing any destination, including aggregates.
    Edge {
        from: BlockId,
        to: BlockId,
        copies: Vec<PhiCopy>,
    },
    If {
        test: Test,
        then_body: Region,
        else_body: Region,
    },
    /// A missing header identifies the dispatch loop. Break and continue always
    /// apply to the innermost loop. Return and unreachable end the invocation.
    Loop {
        header: Option<BlockId>,
        body: Region,
    },
    Break,
    Continue,
    SetPc(BlockId),
    Return(Option<ValueId>),
    Unreachable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    Switch,
    Irreducible,
    MultipleLoopExits,
    OverlappingRegions,
    NestingLimit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub body: Region,
    pub fallback: Option<Fallback>,
}

#[derive(Debug)]
pub struct NaturalLoop {
    pub header: BlockId,
    pub members: BTreeSet<BlockId>,
    pub exits: BTreeSet<BlockId>,
}

#[derive(Debug)]
pub struct Cfg {
    terms: Vec<Terminator>,
    succ: Vec<Vec<BlockId>>,
    pred: Vec<Vec<BlockId>>,
    copies: BTreeMap<(BlockId, BlockId), Vec<PhiCopy>>,
    rpo: Vec<BlockId>,
    dom: Dominators,
    post: Dominators,
    loops: BTreeMap<BlockId, NaturalLoop>,
    fallback: Option<Fallback>,
}

impl Cfg {
    /// Convert the dense, zero-based block numbering from parser.rs.
    pub fn from_air(blocks: &[AirBlock]) -> Result<Self, CfgError> {
        use AirInstrKind::{Br, Phi, Ret};
        let mut terms = Vec::with_capacity(blocks.len());
        for (id, block) in blocks.iter().enumerate() {
            if block.id as usize != id {
                return Err(CfgError::InvalidBlockId(id));
            }
            let (last, body) = block
                .instrs
                .split_last()
                .ok_or(CfgError::InvalidTerminator(id))?;
            if body.iter().any(|i| i.kind.is_terminator()) {
                return Err(CfgError::InvalidTerminator(id));
            }
            terms.push(match last.kind {
                Br {
                    true_bb,
                    false_bb: None,
                    cond: None,
                } => Terminator::Jump(true_bb as usize),
                Br {
                    true_bb,
                    false_bb: Some(f),
                    cond: Some(cond),
                } => Terminator::Branch {
                    cond,
                    then_bb: true_bb as usize,
                    else_bb: f as usize,
                },
                AirInstrKind::Switch {
                    selector,
                    default,
                    ref cases,
                } => Terminator::Switch {
                    selector,
                    default: default as usize,
                    cases: cases.iter().map(|&(v, bb)| (v, bb as usize)).collect(),
                },
                AirInstrKind::Unreachable => Terminator::Unreachable,
                Ret { val } => Terminator::Return(val),
                _ => return Err(CfgError::InvalidTerminator(id)),
            });
        }
        let mut cfg = Self::new(terms)?;
        for (to, block) in blocks.iter().enumerate() {
            let mut in_body = false;
            for inst in &block.instrs {
                let Phi { incoming } = &inst.kind else {
                    in_body = true;
                    continue;
                };
                let dst = inst.result_id.ok_or(CfgError::InvalidPhi(to))?;
                if in_body {
                    return Err(CfgError::InvalidPhi(to));
                }
                let mut sources = BTreeMap::new();
                for &(src, from) in incoming {
                    // LLVM permits duplicate edges with the same incoming value.
                    if sources
                        .insert(from as usize, src)
                        .is_some_and(|old| old != src)
                    {
                        return Err(CfgError::InvalidPhi(to));
                    }
                }
                if !sources.keys().eq(cfg.pred[to].iter()) {
                    return Err(CfgError::InvalidPhi(to));
                }
                for (from, src) in sources {
                    cfg.copies
                        .entry((from, to))
                        .or_default()
                        .push(PhiCopy { dst, src });
                }
            }
        }
        Ok(cfg)
    }

    pub fn new(mut terms: Vec<Terminator>) -> Result<Self, CfgError> {
        let n = terms.len();
        if n == 0 {
            return Err(CfgError::Empty);
        }
        // One extra vertex joins all real exits for reverse-graph dominance.
        let mut succ = vec![vec![]; n + 1];
        let mut pred = vec![vec![]; n + 1];
        for (from, term) in terms.iter_mut().enumerate() {
            let edges = &mut succ[from];
            match term {
                Terminator::Jump(to) => edges.push(*to),
                Terminator::Branch {
                    then_bb, else_bb, ..
                } => edges.extend([*then_bb, *else_bb]),
                Terminator::Switch { default, cases, .. } => {
                    cases.sort_unstable_by_key(|&(value, _)| value);
                    if cases.windows(2).any(|w| w[0].0 == w[1].0) {
                        return Err(CfgError::DuplicateCase(from));
                    }
                    edges.push(*default);
                    edges.extend(cases.iter().map(|&(_, to)| to));
                }
                Terminator::Return(_) | Terminator::Unreachable => {}
            }
            edges.sort_unstable();
            edges.dedup();
            for &to in edges.iter() {
                if to >= n {
                    return Err(CfgError::InvalidTarget { from, to });
                }
                pred[to].push(from);
            }
        }

        let (dom, rpo) = Dominators::compute(0, &succ, &pred);
        for &id in &rpo {
            if succ[id].is_empty() {
                succ[id].push(n);
                pred[n].push(id);
            }
        }
        let (post, _) = Dominators::compute(n, &pred, &succ);
        for &id in &pred[n] {
            succ[id].clear();
        }
        pred.pop();
        succ.pop();

        let mut cfg = Self {
            terms,
            succ,
            pred,
            copies: BTreeMap::new(),
            rpo,
            dom,
            post,
            loops: BTreeMap::new(),
            fallback: None,
        };
        cfg.find_loops();
        Ok(cfg)
    }

    pub fn successors(&self, id: BlockId) -> &[BlockId] {
        &self.succ[id]
    }
    pub fn predecessors(&self, id: BlockId) -> &[BlockId] {
        &self.pred[id]
    }
    pub fn reverse_postorder(&self) -> &[BlockId] {
        &self.rpo
    }
    pub fn loops(&self) -> impl Iterator<Item = &NaturalLoop> {
        self.loops.values()
    }

    pub fn immediate_dominator(&self, id: BlockId) -> Option<BlockId> {
        self.dom.parent[id].filter(|&p| p != id)
    }

    /// None for a virtual join, a dead block or a block with no path to an exit.
    pub fn immediate_postdominator(&self, id: BlockId) -> Option<BlockId> {
        self.dom.parent[id]?;
        self.post.parent[id].filter(|&p| p < self.terms.len())
    }

    fn find_loops(&mut self) {
        for &tail in &self.rpo {
            if matches!(self.terms[tail], Terminator::Switch { .. }) {
                self.fallback.get_or_insert(Fallback::Switch);
            }
            for &header in &self.succ[tail] {
                if self.dom.rank[header] > self.dom.rank[tail] {
                    continue;
                }
                if !self.dom.dominates(header, tail) {
                    self.fallback = Some(Fallback::Irreducible);
                    continue;
                }
                // Walk backwards from all latches, stopping at their shared header.
                let lp = self.loops.entry(header).or_insert_with(|| NaturalLoop {
                    header,
                    members: BTreeSet::from([header]),
                    exits: BTreeSet::new(),
                });
                let mut work = vec![tail];
                while let Some(id) = work.pop() {
                    if self.dom.parent[id].is_some() && lp.members.insert(id) {
                        work.extend(&self.pred[id]);
                    }
                }
            }
        }
        for lp in self.loops.values_mut() {
            for &id in &lp.members {
                lp.exits
                    .extend(self.succ[id].iter().filter(|v| !lp.members.contains(v)));
            }
            if lp.exits.len() > 1 {
                self.fallback.get_or_insert(Fallback::MultipleLoopExits);
            }
        }
    }

    fn edge(&self, from: BlockId, to: BlockId) -> Node {
        Node::Edge {
            from,
            to,
            copies: self.copies.get(&(from, to)).cloned().unwrap_or_default(),
        }
    }

    pub fn structurize(&self) -> Plan {
        let mut builder = Builder {
            cfg: self,
            seen: vec![false; self.terms.len()],
        };
        let result = match self.fallback {
            Some(reason) => Err(reason),
            None => builder.path(0, None, None, 0),
        };
        match result {
            Ok(body) => Plan {
                body,
                fallback: None,
            },
            Err(reason) => {
                let mut ids = self.rpo.clone();
                ids.sort_unstable();
                Plan {
                    fallback: Some(reason),
                    body: vec![
                        Node::SetPc(0),
                        Node::Loop {
                            header: None,
                            body: self.dispatch(&ids),
                        },
                    ],
                }
            }
        }
    }

    // Each chosen leaf executes exactly one block, then transfers to the next
    // dispatch iteration. No other case can overwrite its PHI assignments.
    fn dispatch(&self, ids: &[BlockId]) -> Region {
        if ids.len() > 1 {
            let (lo, hi) = ids.split_at(ids.len() / 2);
            return vec![Node::If {
                test: Test::PcAtLeast(hi[0]),
                then_body: self.dispatch(hi),
                else_body: self.dispatch(lo),
            }];
        }
        let id = ids[0];
        let jump = |to| vec![self.edge(id, to), Node::SetPc(to), Node::Continue];
        let mut body = vec![Node::Block(id)];
        match &self.terms[id] {
            Terminator::Jump(to) => body.extend(jump(*to)),
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => body.push(Node::If {
                test: Test::Value(*cond),
                then_body: jump(*then_bb),
                else_body: jump(*else_bb),
            }),
            Terminator::Switch {
                selector,
                default,
                cases,
            } => {
                body.extend(switch_tree(*selector, *default, cases, &jump));
            }
            Terminator::Return(v) => body.push(Node::Return(*v)),
            Terminator::Unreachable => body.push(Node::Unreachable),
        }
        body
    }
}

fn switch_tree(
    selector: ValueId,
    default: BlockId,
    cases: &[(u64, BlockId)],
    jump: &impl Fn(BlockId) -> Region,
) -> Region {
    match cases {
        [] => jump(default),
        &[(value, to)] => vec![Node::If {
            test: Test::Equal(selector, value),
            then_body: jump(to),
            else_body: jump(default),
        }],
        _ => {
            let (lo, hi) = cases.split_at(cases.len() / 2);
            vec![Node::If {
                test: Test::UnsignedAtLeast(selector, hi[0].0),
                then_body: switch_tree(selector, default, hi, jump),
                else_body: switch_tree(selector, default, lo, jump),
            }]
        }
    }
}

struct Builder<'a> {
    cfg: &'a Cfg,
    seen: Vec<bool>,
}

impl Builder<'_> {
    // Treat a nested loop as a single node with one continuation. An edge to
    // the active header or outside the loop takes precedence over a local join.
    fn transfer(active: Option<&NaturalLoop>, target: BlockId) -> Option<Node> {
        let lp = active?;
        if target == lp.header {
            Some(Node::Continue)
        } else if !lp.members.contains(&target) {
            Some(Node::Break)
        } else {
            None
        }
    }

    fn path(
        &mut self,
        mut id: BlockId,
        stop: Option<BlockId>,
        active: Option<&NaturalLoop>,
        depth: usize,
    ) -> Result<Region, Fallback> {
        // Bound recursion even on adversarial chains of nested branches.
        if depth > 64 {
            return Err(Fallback::NestingLimit);
        }
        let cfg = self.cfg;
        let mut body = Vec::new();
        loop {
            if Some(id) == stop {
                break;
            }
            if active.is_none_or(|lp| lp.header != id) && cfg.loops.contains_key(&id) {
                let nested = &cfg.loops[&id];
                body.push(Node::Loop {
                    header: Some(id),
                    body: self.path(id, None, Some(nested), depth + 1)?,
                });
                let Some(&exit) = nested.exits.first() else {
                    break;
                };
                id = exit;
            } else {
                if std::mem::replace(&mut self.seen[id], true) {
                    return Err(Fallback::OverlappingRegions);
                }
                body.push(Node::Block(id));
                match cfg.terms[id] {
                    Terminator::Return(v) => {
                        body.push(Node::Return(v));
                        break;
                    }
                    Terminator::Unreachable => {
                        body.push(Node::Unreachable);
                        break;
                    }
                    Terminator::Jump(to) => {
                        body.push(cfg.edge(id, to));
                        id = to;
                    }
                    Terminator::Branch {
                        cond,
                        then_bb,
                        else_bb,
                    } => {
                        let join = if then_bb == else_bb {
                            Some(then_bb)
                        } else {
                            cfg.immediate_postdominator(id)
                        }
                        .filter(|&j| Self::transfer(active, j).is_none());
                        let mut arm = |to| -> Result<Region, Fallback> {
                            let mut nodes = vec![cfg.edge(id, to)];
                            if let Some(jump) = Self::transfer(active, to) {
                                nodes.push(jump);
                            } else {
                                nodes.extend(self.path(to, join.or(stop), active, depth + 1)?);
                            }
                            Ok(nodes)
                        };
                        body.push(Node::If {
                            test: Test::Value(cond),
                            then_body: arm(then_bb)?,
                            else_body: arm(else_bb)?,
                        });
                        let Some(next) = join else { break };
                        id = next;
                    }
                    Terminator::Switch { .. } => return Err(Fallback::Switch),
                }
            }
            if let Some(jump) = Self::transfer(active, id) {
                body.push(jump);
                break;
            }
        }
        Ok(body)
    }
}

#[derive(Debug)]
struct Dominators {
    parent: Vec<Option<BlockId>>,
    rank: Vec<usize>,
}

impl Dominators {
    // Cooper-Harvey-Kennedy, as in try_emit_structured_cfg. Iterative DFS keeps
    // straight-line functions off the call stack. Reverse the graph for postdom.
    fn compute(
        root: BlockId,
        succ: &[Vec<BlockId>],
        pred: &[Vec<BlockId>],
    ) -> (Self, Vec<BlockId>) {
        let mut rank = vec![usize::MAX; succ.len()];
        let mut order = Vec::new();
        let mut stack = vec![(root, succ[root].iter())];
        rank[root] = 0;
        while let Some((id, edges)) = stack.last_mut() {
            if let Some(&to) = edges.next() {
                if rank[to] == usize::MAX {
                    rank[to] = 0;
                    stack.push((to, succ[to].iter()));
                }
            } else {
                order.push(*id);
                stack.pop();
            }
        }
        order.reverse();
        for (i, &id) in order.iter().enumerate() {
            rank[id] = i;
        }
        let mut parent = vec![None; succ.len()];
        parent[root] = Some(root);
        loop {
            let mut changed = false;
            for &id in &order[1..] {
                let common = pred[id]
                    .iter()
                    .copied()
                    .filter(|&p| parent[p].is_some())
                    .reduce(|mut a, mut b| {
                        while a != b {
                            if rank[a] > rank[b] {
                                a = parent[a].unwrap();
                            } else {
                                b = parent[b].unwrap();
                            }
                        }
                        a
                    });
                if parent[id] != common {
                    parent[id] = common;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        (Self { parent, rank }, order)
    }

    fn dominates(&self, a: BlockId, mut b: BlockId) -> bool {
        while self.rank[b] > self.rank[a] {
            b = self.parent[b].unwrap();
        }
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{AirInstr, AirType};
    use Terminator::{Jump, Return, Switch};

    fn branch(cond: u32, then_bb: usize, else_bb: usize) -> Terminator {
        Terminator::Branch {
            cond,
            then_bb,
            else_bb,
        }
    }

    #[test]
    fn straight_line_skips_dead_predecessor() {
        let cfg = Cfg::new(vec![Jump(1), Jump(2), Return(Some(7)), Jump(1)]).unwrap();
        assert_eq!(cfg.reverse_postorder(), &[0, 1, 2]);
        assert_eq!(cfg.predecessors(1), &[0, 3]);
        assert_eq!(cfg.immediate_dominator(1), Some(0));
        assert_eq!(cfg.immediate_postdominator(0), Some(1));
        assert_eq!(cfg.immediate_postdominator(3), None);
        assert_eq!(
            cfg.structurize().body,
            vec![
                Node::Block(0),
                cfg.edge(0, 1),
                Node::Block(1),
                cfg.edge(1, 2),
                Node::Block(2),
                Node::Return(Some(7))
            ]
        );
    }

    #[test]
    fn diamond_has_one_join_and_parallel_phi_copies() {
        let instr = |result_id, kind| AirInstr {
            result_id,
            result_ty: AirType::Void,
            kind,
        };
        let jump = || {
            instr(
                None,
                AirInstrKind::Br {
                    true_bb: 3,
                    false_bb: None,
                    cond: None,
                },
            )
        };
        let cfg = Cfg::from_air(&[
            AirBlock {
                id: 0,
                instrs: vec![instr(
                    None,
                    AirInstrKind::Br {
                        true_bb: 1,
                        false_bb: Some(2),
                        cond: Some(13),
                    },
                )],
            },
            AirBlock {
                id: 1,
                instrs: vec![jump()],
            },
            AirBlock {
                id: 2,
                instrs: vec![jump()],
            },
            AirBlock {
                id: 3,
                instrs: vec![
                    instr(
                        Some(9),
                        AirInstrKind::Phi {
                            incoming: vec![(3, 1), (4, 2)],
                        },
                    ),
                    instr(
                        Some(10),
                        AirInstrKind::Phi {
                            incoming: vec![(5, 2), (6, 1)],
                        },
                    ),
                    instr(None, AirInstrKind::Ret { val: Some(9) }),
                ],
            },
        ])
        .unwrap();
        assert_eq!(cfg.immediate_dominator(3), Some(0));
        assert_eq!(cfg.immediate_postdominator(0), Some(3));
        let plan = cfg.structurize();
        assert_eq!(plan.fallback, None);
        let [Node::Block(0), Node::If {
            test: Test::Value(13),
            then_body,
            else_body,
        }, Node::Block(3), Node::Return(Some(9))] = plan.body.as_slice()
        else {
            panic!("{plan:?}")
        };
        assert_eq!(
            then_body,
            &[
                cfg.edge(0, 1),
                Node::Block(1),
                Node::Edge {
                    from: 1,
                    to: 3,
                    copies: vec![PhiCopy { dst: 9, src: 3 }, PhiCopy { dst: 10, src: 6 }]
                }
            ]
        );
        assert_eq!(
            else_body,
            &[
                cfg.edge(0, 2),
                Node::Block(2),
                Node::Edge {
                    from: 2,
                    to: 3,
                    copies: vec![PhiCopy { dst: 9, src: 4 }, PhiCopy { dst: 10, src: 5 }]
                }
            ]
        );
    }

    #[test]
    fn nested_loops_have_distinct_breaks_and_continues() {
        let cfg = Cfg::new(vec![
            Jump(1),
            branch(0, 2, 5),
            branch(1, 3, 4),
            Jump(2),
            Jump(1),
            Return(None),
        ])
        .unwrap();
        assert_eq!(cfg.loops[&1].members, BTreeSet::from([1, 2, 3, 4]));
        assert_eq!(cfg.loops[&2].members, BTreeSet::from([2, 3]));
        let plan = cfg.structurize();
        assert_eq!(plan.fallback, None);
        let Node::Loop {
            header: Some(1),
            body,
        } = &plan.body[2]
        else {
            panic!()
        };
        let Node::If {
            then_body,
            else_body,
            ..
        } = &body[1]
        else {
            panic!()
        };
        assert_eq!(else_body, &[cfg.edge(1, 5), Node::Break]);
        assert_eq!(then_body.last(), Some(&Node::Continue));
        let Node::Loop {
            header: Some(2),
            body,
        } = &then_body[1]
        else {
            panic!()
        };
        let Node::If {
            then_body,
            else_body,
            ..
        } = &body[1]
        else {
            panic!()
        };
        assert_eq!(else_body, &[cfg.edge(2, 4), Node::Break]);
        assert_eq!(then_body.last(), Some(&Node::Continue));
    }

    #[test]
    fn early_break_and_multiple_latches() {
        let cfg = Cfg::new(vec![
            branch(0, 1, 4),
            branch(1, 4, 2),
            branch(2, 0, 3),
            Jump(0),
            Return(None),
        ])
        .unwrap();
        assert_eq!(cfg.loops[&0].exits, BTreeSet::from([4]));
        let plan = cfg.structurize();
        assert_eq!(plan.fallback, None);
        let Node::Loop { body, .. } = &plan.body[0] else {
            panic!()
        };
        let Node::If { then_body, .. } = &body[1] else {
            panic!()
        };
        let Node::If { then_body, .. } = &then_body[2] else {
            panic!()
        };
        assert_eq!(then_body, &[cfg.edge(1, 4), Node::Break]);
    }

    #[test]
    fn infinite_self_loop_and_separate_returns() {
        let cfg = Cfg::new(vec![Jump(0)]).unwrap();
        assert_eq!(cfg.immediate_postdominator(0), None);
        assert_eq!(
            cfg.structurize().body,
            vec![Node::Loop {
                header: Some(0),
                body: vec![Node::Block(0), cfg.edge(0, 0), Node::Continue]
            }]
        );
        let cfg = Cfg::new(vec![branch(0, 1, 2), Return(None), Return(Some(7))]).unwrap();
        assert_eq!(cfg.immediate_postdominator(0), None);
        assert_eq!(cfg.structurize().fallback, None);
    }

    #[test]
    fn irreducible_and_multiple_exits_use_dispatch() {
        for (terms, reason) in [
            (
                vec![branch(0, 1, 2), Jump(2), branch(1, 1, 3), Return(None)],
                Fallback::Irreducible,
            ),
            (
                vec![branch(0, 1, 2), branch(1, 0, 3), Return(None), Return(None)],
                Fallback::MultipleLoopExits,
            ),
        ] {
            let plan = Cfg::new(terms).unwrap().structurize();
            assert_eq!(plan.fallback, Some(reason));
            assert!(matches!(
                &plan.body[..],
                [Node::SetPc(0), Node::Loop { header: None, .. }]
            ));
        }
    }

    #[test]
    fn switch_dispatch_preserves_default_and_high_bit_cases() {
        let cfg = Cfg::new(vec![
            Switch {
                selector: 8,
                default: 1,
                cases: vec![(u64::MAX, 3), (17, 2), (0, 2)],
            },
            Return(None),
            Return(None),
            Return(None),
        ])
        .unwrap();
        assert_eq!(cfg.successors(0), &[1, 2, 3]);
        let plan = cfg.structurize();
        assert_eq!(plan.fallback, Some(Fallback::Switch));
        let Node::Loop { body, .. } = &plan.body[1] else {
            panic!()
        };
        for (val, target) in [(0, 2), (17, 2), (18, 1), (u64::MAX, 3)] {
            let mut nodes = body.as_slice();
            while let Some(node) = nodes.first() {
                match node {
                    Node::Block(0) => nodes = &nodes[1..],
                    Node::If {
                        test,
                        then_body,
                        else_body,
                    } => {
                        let yes = match test {
                            Test::PcAtLeast(id) => *id == 0,
                            Test::Equal(8, v) => val == *v,
                            Test::UnsignedAtLeast(8, v) => val >= *v,
                            _ => panic!(),
                        };
                        nodes = if yes { then_body } else { else_body };
                    }
                    _ => break,
                }
            }
            assert_eq!(
                nodes,
                &[cfg.edge(0, target), Node::SetPc(target), Node::Continue]
            );
        }
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        assert!(matches!(
            Cfg::new(vec![Jump(1)]),
            Err(CfgError::InvalidTarget { .. })
        ));
        assert!(matches!(
            Cfg::new(vec![Switch {
                selector: 0,
                default: 0,
                cases: vec![(1, 0), (1, 0)]
            }]),
            Err(CfgError::DuplicateCase(0))
        ));
        assert!(matches!(
            Cfg::from_air(&[AirBlock {
                id: 0,
                instrs: vec![]
            }]),
            Err(CfgError::InvalidTerminator(0))
        ));
    }
}
