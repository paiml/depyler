//! Reusable HIR statement, target, and expression traversal helpers.

use std::collections::HashMap;

use crate::hir::{AssignTarget, FStringPart, HirComprehension, HirExpr, HirStmt, Symbol};

/// Returns immutable slices of immediate control-flow child bodies (excluding `FunctionDef`).
pub fn child_bodies(stmt: &HirStmt) -> Vec<&[HirStmt]> {
    match stmt {
        HirStmt::If { then_body, else_body, .. } => {
            [Some(then_body.as_slice()), else_body.as_deref()].into_iter().flatten().collect()
        }
        HirStmt::While { body, .. }
        | HirStmt::For { body, .. }
        | HirStmt::With { body, .. }
        | HirStmt::Block(body) => vec![body.as_slice()],
        HirStmt::Try { body, handlers, orelse, finalbody } => {
            let mut out = vec![body.as_slice()];
            out.extend(handlers.iter().map(|h| h.body.as_slice()));
            out.extend([orelse.as_deref(), finalbody.as_deref()].into_iter().flatten());
            out
        }
        _ => vec![],
    }
}

/// Returns mutable slices of immediate control-flow child bodies (excluding `FunctionDef`).
pub fn child_bodies_mut(stmt: &mut HirStmt) -> Vec<&mut [HirStmt]> {
    match stmt {
        HirStmt::If { then_body, else_body, .. } => {
            let mut out = vec![then_body.as_mut_slice()];
            out.extend(else_body.as_deref_mut());
            out
        }
        HirStmt::While { body, .. }
        | HirStmt::For { body, .. }
        | HirStmt::With { body, .. }
        | HirStmt::Block(body) => vec![body.as_mut_slice()],
        HirStmt::Try { body, handlers, orelse, finalbody } => {
            let mut out = vec![body.as_mut_slice()];
            out.extend(handlers.iter_mut().map(|h| h.body.as_mut_slice()));
            out.extend([orelse.as_deref_mut(), finalbody.as_deref_mut()].into_iter().flatten());
            out
        }
        _ => vec![],
    }
}

fn push_call_children<'a>(
    out: &mut Vec<&'a mut HirExpr>,
    args: &'a mut [HirExpr],
    kwargs: &'a mut [(Symbol, HirExpr)],
) {
    out.extend(args);
    out.extend(kwargs.iter_mut().map(|(_, v)| v));
}

fn push_comp_children<'a>(out: &mut Vec<&'a mut HirExpr>, gens: &'a mut [HirComprehension]) {
    for g in gens {
        out.push(&mut g.iter);
        out.extend(&mut g.conditions);
    }
}

/// Returns mutable references to all direct child expressions of `expr`.
pub fn expr_children_mut(expr: &mut HirExpr) -> Vec<&mut HirExpr> {
    let mut out: Vec<&mut HirExpr> = Vec::new();
    match expr {
        HirExpr::Unary { operand: e, .. }
        | HirExpr::Borrow { expr: e, .. }
        | HirExpr::Await { value: e }
        | HirExpr::Attribute { value: e, .. }
        | HirExpr::NamedExpr { value: e, .. }
        | HirExpr::Lambda { body: e, .. }
        | HirExpr::Yield { value: Some(e) } => out.push(e),
        HirExpr::Binary { left: a, right: b, .. } | HirExpr::Index { base: a, index: b } => {
            out.extend([a.as_mut(), b.as_mut()]);
        }
        HirExpr::IfExpr { test: a, body: b, orelse: c } => {
            out.extend([a.as_mut(), b.as_mut(), c.as_mut()]);
        }
        HirExpr::Slice { base, start, stop, step } => out.extend(
            [Some(base.as_mut()), start.as_deref_mut(), stop.as_deref_mut(), step.as_deref_mut()]
                .into_iter()
                .flatten(),
        ),
        HirExpr::List(xs) | HirExpr::Tuple(xs) | HirExpr::Set(xs) | HirExpr::FrozenSet(xs) => {
            out.extend(xs);
        }
        HirExpr::Dict(ps) => ps.iter_mut().for_each(|(k, v)| out.extend([k, v])),
        HirExpr::Call { args, kwargs, .. } => push_call_children(&mut out, args, kwargs),
        HirExpr::MethodCall { object: o, args, kwargs, .. }
        | HirExpr::DynamicCall { callee: o, args, kwargs } => {
            out.push(o);
            push_call_children(&mut out, args, kwargs);
        }
        HirExpr::FString { parts } => out.extend(parts.iter_mut().filter_map(|p| match p {
            FStringPart::Expr(e) => Some(e.as_mut()),
            FStringPart::Literal(_) => None,
        })),
        HirExpr::ListComp { element: a, generators: gs }
        | HirExpr::SetComp { element: a, generators: gs }
        | HirExpr::GeneratorExp { element: a, generators: gs } => {
            out.push(a);
            push_comp_children(&mut out, gs);
        }
        HirExpr::DictComp { key: a, value: b, generators: gs } => {
            out.extend([a.as_mut(), b.as_mut()]);
            push_comp_children(&mut out, gs);
        }
        HirExpr::SortByKey { iterable, key_body, reverse_expr, .. } => {
            out.extend([iterable.as_mut(), key_body.as_mut()]);
            out.extend(reverse_expr.as_deref_mut());
        }
        HirExpr::Var(_) | HirExpr::Literal(_) | HirExpr::Yield { value: None } => {}
    }
    out
}

type Ren = HashMap<String, String>;

fn rename_sym(s: &mut String, ren: &Ren) {
    if let Some(n) = ren.get(s) {
        *s = n.clone();
    }
}

fn without_bound<'a>(ren: &Ren, bound: impl Iterator<Item = &'a str>) -> Ren {
    let mut sub = ren.clone();
    for b in bound {
        sub.remove(b);
    }
    sub
}

fn rename_gens(gens: &mut [HirComprehension], ren: &Ren) -> Ren {
    let mut cur = ren.clone();
    for g in gens {
        rename_expr(&mut g.iter, &cur);
        let toks = g.target.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        cur = without_bound(&cur, toks.filter(|s| !s.is_empty()));
        g.conditions.iter_mut().for_each(|c| rename_expr(c, &cur));
    }
    cur
}

/// Recursively renames variable references in `expr`, respecting binder shadowing.
#[allow(clippy::implicit_hasher)]
pub fn rename_expr(expr: &mut HirExpr, ren: &HashMap<String, String>) {
    if ren.is_empty() {
        return;
    }
    if let HirExpr::NamedExpr { target: s, .. } | HirExpr::Call { func: s, .. } = expr {
        rename_sym(s, ren);
    }
    match expr {
        HirExpr::Var(s) => rename_sym(s, ren),
        HirExpr::Lambda { params, body } => {
            rename_expr(body, &without_bound(ren, params.iter().map(String::as_str)));
        }
        HirExpr::SortByKey { iterable, key_params, key_body, reverse_expr } => {
            rename_expr(iterable, ren);
            reverse_expr.as_deref_mut().into_iter().for_each(|r| rename_expr(r, ren));
            rename_expr(key_body, &without_bound(ren, key_params.iter().map(String::as_str)));
        }
        HirExpr::ListComp { element, generators }
        | HirExpr::SetComp { element, generators }
        | HirExpr::GeneratorExp { element, generators } => {
            rename_expr(element, &rename_gens(generators, ren));
        }
        HirExpr::DictComp { key, value, generators } => {
            let sub = rename_gens(generators, ren);
            rename_expr(key, &sub);
            rename_expr(value, &sub);
        }
        _ => expr_children_mut(expr).into_iter().for_each(|c| rename_expr(c, ren)),
    }
}

/// Recursively renames target symbols and embedded expressions in `target` according to `ren`.
#[allow(clippy::implicit_hasher)]
pub fn rename_target(target: &mut AssignTarget, ren: &HashMap<String, String>) {
    if ren.is_empty() {
        return;
    }
    match target {
        AssignTarget::Symbol(s) => rename_sym(s, ren),
        AssignTarget::Index { base, index } => {
            rename_expr(base, ren);
            rename_expr(index, ren);
        }
        AssignTarget::Attribute { value, .. } => rename_expr(value, ren),
        AssignTarget::Tuple(items) => items.iter_mut().for_each(|t| rename_target(t, ren)),
    }
}
