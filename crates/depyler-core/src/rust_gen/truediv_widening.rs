//! GH-303: Preserve `f64` precision for locals and division temps receiving `/`.

use super::context::CodeGenContext;
use crate::hir::*;
use depyler_hir::walk::{child_bodies, child_bodies_mut, rename_expr, rename_target};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

struct Plan {
    pn: HashSet<String>,
    fv: HashSet<String>,
    nested: HashSet<String>,
    hit: bool,
}

impl Plan {
    fn from_func(func: &HirFunction) -> Option<Self> {
        let pn = func.params.iter().map(|p| p.name.clone()).collect();
        let fv: HashSet<_> = func
            .params
            .iter()
            .filter(|p| matches!(p.ty, Type::Float))
            .map(|p| p.name.clone())
            .collect();
        let (init_len, mut plan) = (fv.len(), Self { pn, fv, nested: HashSet::new(), hit: false });
        while plan.scan(&func.body, false) {}
        (plan.hit || plan.fv.len() > init_len).then_some(plan)
    }

    fn scan(&mut self, stmts: &[HirStmt], in_nested: bool) -> bool {
        let mut chg = false;
        for s in stmts {
            if let HirStmt::Assign { target: AssignTarget::Symbol(n), value, .. } = s {
                if expr_is_float(value, &self.fv) {
                    if self.pn.contains(n) {
                        self.hit = true;
                        if in_nested {
                            self.nested.insert(n.clone());
                        }
                    } else {
                        chg |= self.fv.insert(n.clone());
                    }
                }
            }
            let cn = in_nested || !matches!(s, HirStmt::Block(_));
            child_bodies(s).into_iter().for_each(|b| chg |= self.scan(b, cn));
        }
        chg
    }

    fn activate(&self, stmts: &[HirStmt], ren: &mut HashMap<String, String>) {
        for s in (!self.nested.is_empty()).then_some(stmts).into_iter().flatten() {
            if let HirStmt::Assign { target: AssignTarget::Symbol(n), .. } = s {
                if self.nested.contains(n) {
                    ren.entry(n.clone()).or_insert_with(|| format!("_div_{n}"));
                }
            }
            child_bodies(s).into_iter().for_each(|b| self.activate(b, ren));
        }
    }

    fn hoist_nested(&mut self, body: &mut Vec<HirStmt>) -> usize {
        let mut names: Vec<_> = self.nested.iter().cloned().collect();
        names.sort();
        let stmts = names.iter().map(|p| {
            let r = format!("_div_{p}");
            self.fv.insert(r.clone());
            let (target, value) = (AssignTarget::Symbol(r), float_call(HirExpr::Var(p.clone())));
            HirStmt::Assign { target, value, type_annotation: Some(Type::Float) }
        });
        body.splice(0..0, stmts);
        names.len()
    }

    fn rewrite_stmts(&mut self, stmts: &mut [HirStmt], ren: &mut HashMap<String, String>) {
        for stmt in stmts {
            match stmt {
                HirStmt::Assign { .. } => self.rewrite_assign(stmt, ren),
                HirStmt::Return(Some(e)) | HirStmt::Expr(e) => rename_expr(e, ren),
                HirStmt::Raise { exception: a, cause: b } => {
                    [a, b].into_iter().flatten().for_each(|e| rename_expr(e, ren));
                }
                HirStmt::Assert { test, msg } => {
                    rename_expr(test, ren);
                    msg.iter_mut().for_each(|e| rename_expr(e, ren));
                }
                HirStmt::Block(inner) => self.rewrite_stmts(inner, ren),
                HirStmt::While { condition, body } => {
                    self.activate(body, ren);
                    rename_expr(condition, ren);
                    self.rewrite_stmts(body, &mut ren.clone());
                }
                _ => self.rewrite_compound(stmt, ren),
            }
        }
    }

    fn rewrite_compound(&mut self, stmt: &mut HirStmt, ren: &mut HashMap<String, String>) {
        if let HirStmt::If { condition: e, .. } | HirStmt::With { context: e, .. } = stmt {
            rename_expr(e, ren);
        } else if let HirStmt::For { target, iter, .. } = stmt {
            rename_expr(iter, ren);
            rename_target(target, ren);
        }
        let bs = child_bodies_mut(stmt);
        bs.iter().for_each(|b| self.activate(b, ren));
        bs.into_iter().for_each(|b| self.rewrite_stmts(b, &mut ren.clone()));
    }

    fn rewrite_assign(&mut self, stmt: &mut HirStmt, ren: &mut HashMap<String, String>) {
        let HirStmt::Assign { target, value, type_annotation } = stmt else { return };
        rename_expr(value, ren);
        let AssignTarget::Symbol(name) = target else { return rename_target(target, ren) };
        if let Some(new_name) = ren.get(name) {
            *name = new_name.clone();
        } else if !self.fv.contains(name) {
            let can_rebind = self.nested.contains(name) || expr_is_float(value, &self.fv);
            if !(self.pn.contains(name) && can_rebind) {
                return;
            }
            let rebound = format!("_div_{name}");
            ren.insert(name.clone(), rebound.clone());
            self.fv.insert(rebound.clone());
            *name = rebound;
        }
        *type_annotation = Some(Type::Float);
        promote_int_expr(value, &self.fv);
    }
}

pub(super) fn widen_module(module: &HirModule) -> Cow<'_, HirModule> {
    let plans: Vec<_> = module.functions.iter().map(Plan::from_func).collect();
    if plans.iter().all(Option::is_none) {
        return Cow::Borrowed(module);
    }
    let mut out = module.clone();
    for (func, mut p) in out.functions.iter_mut().zip(plans).filter_map(|(f, p)| p.map(|p| (f, p)))
    {
        let n = p.hoist_nested(&mut func.body);
        p.rewrite_stmts(&mut func.body[n..], &mut HashMap::new());
    }
    Cow::Owned(out)
}

pub(super) fn mark_needed_error_types(module: &HirModule, ctx: &mut CodeGenContext) {
    ctx.needs_zerodivisionerror |= module.functions.iter().any(|f| {
        f.properties.can_fail && f.properties.error_types.iter().any(|e| e == "ZeroDivisionError")
    });
}

fn is_non_numeric(e: &HirExpr) -> bool {
    matches!(e, HirExpr::List(_) | HirExpr::Dict(_) | HirExpr::Tuple(_) | HirExpr::Set(_))
        || matches!(e, HirExpr::Literal(l) if !matches!(l, Literal::Int(_) | Literal::Float(_)))
        || matches!(e, HirExpr::Call { func, .. } if func == "Path")
}

fn expr_is_float(expr: &HirExpr, fv: &HashSet<String>) -> bool {
    use BinOp::*;
    match expr {
        HirExpr::Literal(Literal::Float(_)) => true,
        HirExpr::Call { func, .. } => func == "float",
        HirExpr::Binary { op: Div, left, right } => !is_non_numeric(left) && !is_non_numeric(right),
        HirExpr::Var(n) => fv.contains(n),
        HirExpr::Unary { operand: e, .. } => expr_is_float(e, fv),
        HirExpr::IfExpr { body: a, orelse: b, .. }
        | HirExpr::Binary { op: Add | Sub | Mul | Mod | Pow, left: a, right: b } => {
            expr_is_float(a, fv) || expr_is_float(b, fv)
        }
        _ => false,
    }
}

fn float_call(arg: HirExpr) -> HirExpr {
    HirExpr::Call { func: "float".into(), args: vec![arg], kwargs: vec![] }
}

fn promote_int_expr(v: &mut HirExpr, fv: &HashSet<String>) {
    if !expr_is_float(v, fv) && !is_non_numeric(v) {
        match v {
            HirExpr::Literal(Literal::Int(k)) => *v = HirExpr::Literal(Literal::Float(*k as f64)),
            HirExpr::FString { .. } | HirExpr::Lambda { .. } => {}
            _ => *v = float_call(v.clone()),
        }
    }
}
