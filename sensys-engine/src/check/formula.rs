//! Formulas in disjunctive normal form over variable constraints, with a hard
//! size cap so every question is answered in bounded, deterministic time.
use super::domain::{solve, CmpOp, Constraints, VarType, Witness};
use crate::optimizer::reference::Value;
use std::collections::BTreeMap;

/// Most cubes a formula may hold. Past it, an expression becomes opaque and a
/// question gets no answer (and so no warning).
pub(crate) const CAP: usize = 256;

/// A boolean-context result: TRUE, FALSE, a MISSING fault or an ERROR fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Res {
    T,
    F,
    M,
    E,
}

pub(crate) type Var = usize;

/// Where a variable lives: `event` or `env`, and the path below it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct VarKey {
    pub env: bool,
    pub segments: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct VarInfo {
    pub key: VarKey,
    pub ty: VarType,
    /// Whether the value can be absent (an optional field).
    pub optional: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Vars {
    pub list: Vec<VarInfo>,
}

impl Vars {
    pub fn intern(&mut self, info: VarInfo) -> Var {
        if let Some(i) = self.list.iter().position(|v| v.key == info.key) {
            return i;
        }
        self.list.push(info);
        self.list.len() - 1
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Lit {
    Missing(Var),
    Present(Var),
    /// The variable is present and `var op value`.
    Cmp(Var, CmpOp, Value),
    /// The variable is present and is (true) or is not (false) in the set.
    In(Var, bool, Vec<Value>),
    /// An expression the checker does not interpret evaluated to this result.
    Opaque(usize, Res),
}

/// A conjunction of literals, sorted and deduplicated.
pub(crate) type Cube = Vec<Lit>;

/// A disjunction of satisfiable cubes. Empty is FALSE; one empty cube is TRUE.
/// Every cube is checked when built, so a formula is satisfiable iff it is
/// not empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dnf(pub Vec<Cube>);

impl Dnf {
    pub fn falsum() -> Self {
        Self(Vec::new())
    }
    pub fn verum() -> Self {
        Self(vec![Vec::new()])
    }
    pub fn lit(vars: &Vars, lit: Lit) -> Self {
        let cube = vec![lit];
        Self(if model(vars, &cube).is_some() { vec![cube] } else { Vec::new() })
    }
    pub fn is_sat(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn or(&self, other: &Dnf) -> Option<Dnf> {
        let mut cubes = self.0.clone();
        for c in &other.0 {
            if !cubes.contains(c) {
                cubes.push(c.clone());
            }
        }
        (cubes.len() <= CAP).then_some(Dnf(cubes))
    }

    pub fn and(&self, vars: &Vars, other: &Dnf) -> Option<Dnf> {
        let mut cubes: Vec<Cube> = Vec::new();
        for a in &self.0 {
            for b in &other.0 {
                let mut cube: Cube = a.iter().chain(b).cloned().collect();
                cube.sort();
                cube.dedup();
                if !cubes.contains(&cube) && model(vars, &cube).is_some() {
                    cubes.push(cube);
                    if cubes.len() > CAP {
                        return None;
                    }
                }
            }
        }
        Some(Dnf(cubes))
    }
}

/// One satisfying assignment: a witness per constrained variable, and the
/// result chosen for each opaque expression.
#[derive(Debug, Clone, Default)]
pub(crate) struct Model {
    pub values: BTreeMap<Var, Witness>,
    pub opaque: BTreeMap<usize, Res>,
}

/// A model of `cube`, or `None` when it is contradictory.
pub(crate) fn model(vars: &Vars, cube: &Cube) -> Option<Model> {
    let mut per_var: BTreeMap<Var, Constraints> = BTreeMap::new();
    let mut out = Model::default();
    for lit in cube {
        match lit {
            Lit::Missing(v) => per_var.entry(*v).or_default().missing = true,
            Lit::Present(v) => per_var.entry(*v).or_default().present = true,
            Lit::Cmp(v, op, value) => per_var.entry(*v).or_default().cmps.push((*op, value)),
            Lit::In(v, positive, set) => per_var.entry(*v).or_default().sets.push((*positive, set)),
            Lit::Opaque(id, res) => {
                if *out.opaque.entry(*id).or_insert(*res) != *res {
                    return None;
                }
            }
        }
    }
    for (v, c) in per_var {
        let info = &vars.list[v];
        if c.missing && !info.optional {
            return None;
        }
        out.values.insert(v, solve(info.ty, &c)?);
    }
    Some(out)
}
