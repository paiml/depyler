//! GH-303: Preserve `f64` precision for locals and division temps receiving `/`.

use super::context::CodeGenContext;
use crate::hir::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

pub(super) fn widen_module(module: &HirModule) -> Cow<'_, HirModule> {
    let plans: Vec<_> = module.functions.iter().map(collect_float_plan).collect();
    if plans.iter().all(|(fv, pr)| fv.is_empty() && !*pr) {
        return Cow::Borrowed(module);
    }
    let mut out = module.clone();
    for (func, (fv, chg)) in out.functions.iter_mut().zip(plans) {
        if !fv.is_empty() || chg {
            let pn: HashSet<String> = func.params.iter().map(|p| p.name.clone()).collect();
            rewrite_stmts(&mut func.body, &pn, &fv, &mut HashMap::new());
        }
    }
    Cow::Owned(out)
}

pub(super) fn mark_needed_error_types(module: &HirModule, ctx: &mut CodeGenContext) {
    if module
        .functions
        .iter()
        .any(|f| f.properties.can_fail && f.properties.error_types == ["ZeroDivisionError"])
    {
        ctx.needs_zerodivisionerror = true;
    }
}

fn collect_float_plan(func: &HirFunction) -> (HashSet<String>, bool) {
    let pn: HashSet<String> = func.params.iter().map(|p| p.name.clone()).collect();
    let mut fv: HashSet<String> = func
        .params
        .iter()
        .filter(|p| matches!(p.ty, Type::Float))
        .map(|p| p.name.clone())
        .collect();
    let (init_len, mut param_rebound) = (fv.len(), false);
    while scan_stmts(&func.body, &pn, &mut fv, &mut param_rebound) {}
    let changed = param_rebound || fv.len() > init_len;
    (if changed { fv } else { HashSet::new() }, param_rebound)
}

fn expr_is_float(expr: &HirExpr, fv: &HashSet<String>) -> bool {
    match expr {
        HirExpr::Literal(Literal::Float(_)) | HirExpr::Binary { op: BinOp::Div, .. } => true,
        HirExpr::Var(n) => fv.contains(n),
        HirExpr::Unary { operand, .. } => expr_is_float(operand, fv),
        HirExpr::IfExpr { body, orelse, .. } => {
            expr_is_float(body, fv) || expr_is_float(orelse, fv)
        }
        HirExpr::Binary {
            op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Mod | BinOp::Pow,
            left,
            right,
        } => expr_is_float(left, fv) || expr_is_float(right, fv),
        _ => false,
    }
}

fn scan_stmts(
    stmts: &[HirStmt],
    pn: &HashSet<String>,
    fv: &mut HashSet<String>,
    hit: &mut bool,
) -> bool {
    let mut chg = false;
    for s in stmts {
        match s {
            HirStmt::Assign { target: AssignTarget::Symbol(n), value, .. }
                if expr_is_float(value, fv) =>
            {
                if pn.contains(n) {
                    *hit = true;
                } else {
                    chg |= fv.insert(n.clone());
                }
            }
            HirStmt::If { then_body, else_body, .. } => {
                chg |= scan_stmts(then_body, pn, fv, hit)
                    | else_body.as_deref().is_some_and(|e| scan_stmts(e, pn, fv, hit));
            }
            HirStmt::While { body, .. }
            | HirStmt::For { body, .. }
            | HirStmt::With { body, .. } => {
                chg |= scan_stmts(body, pn, fv, hit);
            }
            _ => {}
        }
    }
    chg
}

fn rewrite_stmts(
    stmts: &mut [HirStmt],
    pn: &HashSet<String>,
    fv: &HashSet<String>,
    ren: &mut HashMap<String, String>,
) {
    for stmt in stmts {
        match stmt {
            HirStmt::Assign { .. } => rewrite_assign(stmt, pn, fv, ren),
            HirStmt::Return(Some(e)) | HirStmt::Expr(e) => rename_if_needed(e, ren),
            HirStmt::If { condition, then_body, else_body } => {
                rename_if_needed(condition, ren);
                rewrite_stmts(then_body, pn, fv, ren);
                if let Some(e) = else_body {
                    rewrite_stmts(e, pn, fv, ren);
                }
            }
            HirStmt::While { condition: e, body } | HirStmt::For { iter: e, body, .. } => {
                rename_if_needed(e, ren);
                rewrite_stmts(body, pn, fv, ren);
            }
            HirStmt::With { body, .. } => rewrite_stmts(body, pn, fv, ren),
            _ => {}
        }
    }
}

fn rewrite_assign(
    stmt: &mut HirStmt,
    pn: &HashSet<String>,
    fv: &HashSet<String>,
    ren: &mut HashMap<String, String>,
) {
    let HirStmt::Assign { target: AssignTarget::Symbol(name), value, type_annotation } = stmt
    else {
        return;
    };
    rename_if_needed(value, ren);
    if let Some(new_name) = ren.get(name).cloned() {
        *name = new_name;
        *type_annotation = Some(Type::Float);
    } else if fv.contains(name) {
        *type_annotation = Some(Type::Float);
        promote_int_expr(value, fv);
    } else if pn.contains(name) && expr_is_float(value, fv) {
        let rebound = format!("_div_{name}");
        ren.insert(name.clone(), rebound.clone());
        *name = rebound;
        *type_annotation = Some(Type::Float);
    }
}

fn promote_int_expr(value: &mut HirExpr, fv: &HashSet<String>) {
    if expr_is_float(value, fv) {
        return;
    }
    if let HirExpr::Literal(Literal::Int(k)) = value {
        *value = HirExpr::Literal(Literal::Float(*k as f64));
    } else if matches!(value, HirExpr::Var(_) | HirExpr::Binary { .. } | HirExpr::Unary { .. }) {
        *value = HirExpr::Call { func: "float".into(), args: vec![value.clone()], kwargs: vec![] };
    }
}

fn rename_if_needed(expr: &mut HirExpr, ren: &HashMap<String, String>) {
    if !ren.is_empty() {
        rename_expr(expr, ren);
    }
}

fn rename_expr(expr: &mut HirExpr, ren: &HashMap<String, String>) {
    match expr {
        HirExpr::Var(s) => {
            if let Some(new) = ren.get(s) {
                *s = new.clone();
            }
        }
        HirExpr::Unary { operand, .. } => rename_expr(operand, ren),
        HirExpr::Binary { left: a, right: b, .. } => {
            rename_expr(a, ren);
            rename_expr(b, ren);
        }
        HirExpr::Call { args, kwargs, .. } => {
            args.iter_mut().for_each(|a| rename_expr(a, ren));
            kwargs.iter_mut().for_each(|(_, v)| rename_expr(v, ren));
        }
        HirExpr::FString { parts } => parts.iter_mut().for_each(|p| {
            if let FStringPart::Expr(e) = p {
                rename_expr(e, ren);
            }
        }),
        _ => {}
    }
}
