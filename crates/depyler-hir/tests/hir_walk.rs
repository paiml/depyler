use std::collections::HashMap;

use depyler_hir::hir::{
    AssignTarget, BinOp, ExceptHandler, FStringPart, HirComprehension, HirExpr, HirStmt, Literal,
    Type, UnaryOp,
};
use depyler_hir::walk::{
    child_bodies, child_bodies_mut, expr_children_mut, rename_expr, rename_target,
};
use smallvec::SmallVec;

fn var(name: &str) -> HirExpr {
    HirExpr::Var(name.to_string())
}

fn int_lit(n: i64) -> HirExpr {
    HirExpr::Literal(Literal::Int(n))
}

fn pass() -> HirStmt {
    HirStmt::Pass
}

fn expr_stmt(name: &str) -> HirStmt {
    HirStmt::Expr(var(name))
}

#[test]
fn child_bodies_covers_all_stmt_shapes() {
    let if_no_else =
        HirStmt::If { condition: var("c"), then_body: vec![expr_stmt("a")], else_body: None };
    assert_eq!(child_bodies(&if_no_else).len(), 1);

    let if_with_else = HirStmt::If {
        condition: var("c"),
        then_body: vec![expr_stmt("a")],
        else_body: Some(vec![expr_stmt("b")]),
    };
    let slices = child_bodies(&if_with_else);
    assert_eq!(slices.len(), 2);
    assert_eq!(slices[0], &[expr_stmt("a")]);
    assert_eq!(slices[1], &[expr_stmt("b")]);

    let while_stmt = HirStmt::While { condition: var("c"), body: vec![pass()] };
    assert_eq!(child_bodies(&while_stmt).len(), 1);

    let for_stmt = HirStmt::For {
        target: AssignTarget::Symbol("i".to_string()),
        iter: var("xs"),
        body: vec![pass()],
    };
    assert_eq!(child_bodies(&for_stmt).len(), 1);

    let with_stmt =
        HirStmt::With { context: var("ctx"), target: None, body: vec![pass()], is_async: false };
    assert_eq!(child_bodies(&with_stmt).len(), 1);

    let block_stmt = HirStmt::Block(vec![pass(), expr_stmt("x")]);
    assert_eq!(child_bodies(&block_stmt), vec![&[pass(), expr_stmt("x")][..]]);

    let try_stmt = HirStmt::Try {
        body: vec![expr_stmt("t")],
        handlers: vec![
            ExceptHandler { exception_type: None, name: None, body: vec![expr_stmt("h1")] },
            ExceptHandler {
                exception_type: Some("ValueError".to_string()),
                name: Some("e".to_string()),
                body: vec![expr_stmt("h2")],
            },
        ],
        orelse: Some(vec![expr_stmt("o")]),
        finalbody: Some(vec![expr_stmt("f")]),
    };
    let try_slices = child_bodies(&try_stmt);
    assert_eq!(try_slices.len(), 5);
    assert_eq!(try_slices[0], &[expr_stmt("t")]);
    assert_eq!(try_slices[1], &[expr_stmt("h1")]);
    assert_eq!(try_slices[2], &[expr_stmt("h2")]);
    assert_eq!(try_slices[3], &[expr_stmt("o")]);
    assert_eq!(try_slices[4], &[expr_stmt("f")]);

    let fn_def = HirStmt::FunctionDef {
        name: "inner".to_string(),
        params: Box::new(SmallVec::new()),
        ret_type: Type::None,
        body: vec![pass()],
        docstring: None,
    };
    for leaf in [
        HirStmt::Assign {
            target: AssignTarget::Symbol("x".to_string()),
            value: int_lit(1),
            type_annotation: None,
        },
        HirStmt::Return(None),
        expr_stmt("z"),
        HirStmt::Raise { exception: None, cause: None },
        HirStmt::Break { label: None },
        HirStmt::Continue { label: None },
        HirStmt::Assert { test: var("ok"), msg: None },
        pass(),
        fn_def,
    ] {
        assert!(child_bodies(&leaf).is_empty());
    }
}

#[test]
fn child_bodies_mut_updates_nested_statements() {
    let mut try_stmt = HirStmt::Try {
        body: vec![expr_stmt("t")],
        handlers: vec![ExceptHandler {
            exception_type: None,
            name: None,
            body: vec![expr_stmt("h")],
        }],
        orelse: Some(vec![expr_stmt("o")]),
        finalbody: Some(vec![expr_stmt("f")]),
    };
    for body in child_bodies_mut(&mut try_stmt) {
        body[0] = pass();
    }
    assert!(child_bodies(&try_stmt).iter().all(|b| b == &[pass()]));

    let mut if_stmt = HirStmt::If {
        condition: var("c"),
        then_body: vec![expr_stmt("a")],
        else_body: Some(vec![expr_stmt("b")]),
    };
    for body in child_bodies_mut(&mut if_stmt) {
        body[0] = pass();
    }
    assert_eq!(child_bodies(&if_stmt), vec![&[pass()][..], &[pass()][..]]);

    let mut block = HirStmt::Block(vec![expr_stmt("k")]);
    child_bodies_mut(&mut block)[0][0] = pass();
    assert_eq!(child_bodies(&block), vec![&[pass()][..]]);

    let mut leaf = pass();
    assert!(child_bodies_mut(&mut leaf).is_empty());
}

#[test]
fn expr_children_mut_visits_all_child_expressions() {
    assert!(expr_children_mut(&mut int_lit(1)).is_empty());
    assert!(expr_children_mut(&mut var("x")).is_empty());
    assert!(expr_children_mut(&mut HirExpr::Yield { value: None }).is_empty());

    let mut single_cases = [
        HirExpr::Unary { op: UnaryOp::Neg, operand: Box::new(var("u")) },
        HirExpr::Borrow { expr: Box::new(var("b")), mutable: false },
        HirExpr::Await { value: Box::new(var("aw")) },
        HirExpr::Attribute { value: Box::new(var("at")), attr: "f".to_string() },
        HirExpr::NamedExpr { target: "n".to_string(), value: Box::new(var("ne")) },
        HirExpr::Yield { value: Some(Box::new(var("y"))) },
        HirExpr::Lambda { params: vec!["p".to_string()], body: Box::new(var("lb")) },
    ];
    for expr in &mut single_cases {
        let mut children = expr_children_mut(expr);
        assert_eq!(children.len(), 1);
        *children[0] = int_lit(99);
        assert_eq!(expr_children_mut(expr), vec![&mut int_lit(99)]);
    }

    let mut slice = HirExpr::Slice {
        base: Box::new(var("s")),
        start: Some(Box::new(int_lit(0))),
        stop: None,
        step: Some(Box::new(int_lit(2))),
    };
    assert_eq!(expr_children_mut(&mut slice).len(), 3);

    let mut call = HirExpr::Call {
        func: "f".to_string(),
        args: vec![var("a")],
        kwargs: vec![("k".to_string(), var("kw"))],
    };
    assert_eq!(expr_children_mut(&mut call).len(), 2);

    let mut mcall = HirExpr::MethodCall {
        object: Box::new(var("obj")),
        method: "m".to_string(),
        args: vec![var("a1"), var("a2")],
        kwargs: vec![("k".to_string(), var("kw"))],
    };
    assert_eq!(expr_children_mut(&mut mcall).len(), 4);

    let mut dcall = HirExpr::DynamicCall {
        callee: Box::new(var("fn_var")),
        args: vec![var("a")],
        kwargs: vec![],
    };
    assert_eq!(expr_children_mut(&mut dcall).len(), 2);

    let mut dict = HirExpr::Dict(vec![(var("k1"), var("v1")), (var("k2"), var("v2"))]);
    assert_eq!(expr_children_mut(&mut dict).len(), 4);

    let mut fstr = HirExpr::FString {
        parts: vec![
            FStringPart::Literal("hi ".to_string()),
            FStringPart::Expr(Box::new(var("name"))),
        ],
    };
    assert_eq!(expr_children_mut(&mut fstr).len(), 1);

    let mut dict_comp = HirExpr::DictComp {
        key: Box::new(var("k")),
        value: Box::new(var("v")),
        generators: vec![HirComprehension {
            target: "i".to_string(),
            iter: Box::new(var("items")),
            conditions: vec![var("cond1"), var("cond2")],
        }],
    };
    assert_eq!(expr_children_mut(&mut dict_comp).len(), 5);

    let mut sort = HirExpr::SortByKey {
        iterable: Box::new(var("xs")),
        key_params: vec!["x".to_string()],
        key_body: Box::new(var("x")),
        reverse_expr: Some(Box::new(var("rev"))),
    };
    assert_eq!(expr_children_mut(&mut sort).len(), 3);
}

#[test]
fn rename_expr_handles_shadowing_and_recursion() {
    let ren = HashMap::from([
        ("x".to_string(), "_div_x".to_string()),
        ("y".to_string(), "_div_y".to_string()),
    ]);

    let mut expr = HirExpr::Binary {
        op: BinOp::Add,
        left: Box::new(var("x")),
        right: Box::new(HirExpr::Lambda {
            params: vec!["x".to_string()],
            body: Box::new(HirExpr::Binary {
                op: BinOp::Mul,
                left: Box::new(var("x")),
                right: Box::new(var("y")),
            }),
        }),
    };
    rename_expr(&mut expr, &ren);

    let expected = HirExpr::Binary {
        op: BinOp::Add,
        left: Box::new(var("_div_x")),
        right: Box::new(HirExpr::Lambda {
            params: vec!["x".to_string()],
            body: Box::new(HirExpr::Binary {
                op: BinOp::Mul,
                left: Box::new(var("x")),
                right: Box::new(var("_div_y")),
            }),
        }),
    };
    assert_eq!(expr, expected);

    // Empty map is a no-op
    let mut untouched = var("x");
    rename_expr(&mut untouched, &HashMap::new());
    assert_eq!(untouched, var("x"));
}

#[test]
fn rename_target_handles_all_variants() {
    let ren = HashMap::from([
        ("a".to_string(), "_div_a".to_string()),
        ("b".to_string(), "_div_b".to_string()),
        ("i".to_string(), "_div_i".to_string()),
        ("obj".to_string(), "_div_obj".to_string()),
    ]);

    let mut target = AssignTarget::Tuple(vec![
        AssignTarget::Symbol("a".to_string()),
        AssignTarget::Symbol("keep".to_string()),
        AssignTarget::Index { base: Box::new(var("b")), index: Box::new(var("i")) },
        AssignTarget::Attribute { value: Box::new(var("obj")), attr: "a".to_string() },
    ]);
    rename_target(&mut target, &ren);

    let expected = AssignTarget::Tuple(vec![
        AssignTarget::Symbol("_div_a".to_string()),
        AssignTarget::Symbol("keep".to_string()),
        AssignTarget::Index { base: Box::new(var("_div_b")), index: Box::new(var("_div_i")) },
        AssignTarget::Attribute { value: Box::new(var("_div_obj")), attr: "a".to_string() },
    ]);
    assert_eq!(target, expected);

    let mut untouched = AssignTarget::Symbol("a".to_string());
    rename_target(&mut untouched, &HashMap::new());
    assert_eq!(untouched, AssignTarget::Symbol("a".to_string()));
}

#[test]
fn rename_expr_respects_comprehension_and_sort_binders() {
    let ren = HashMap::from([
        ("x".to_string(), "_div_x".to_string()),
        ("w".to_string(), "_div_w".to_string()),
        ("y".to_string(), "_div_y".to_string()),
        ("z".to_string(), "_div_z".to_string()),
    ]);

    let mut list_comp = HirExpr::ListComp {
        element: Box::new(HirExpr::Tuple(vec![var("x"), var("y"), var("z")])),
        generators: vec![
            HirComprehension {
                target: "(x, w)".to_string(),
                iter: Box::new(var("x")),
                conditions: vec![var("w"), var("z")],
            },
            HirComprehension {
                target: "y".to_string(),
                iter: Box::new(HirExpr::Tuple(vec![var("x"), var("y")])),
                conditions: vec![var("x"), var("y"), var("z")],
            },
        ],
    };
    rename_expr(&mut list_comp, &ren);
    assert_eq!(
        list_comp,
        HirExpr::ListComp {
            element: Box::new(HirExpr::Tuple(vec![var("x"), var("y"), var("_div_z")])),
            generators: vec![
                HirComprehension {
                    target: "(x, w)".to_string(),
                    iter: Box::new(var("_div_x")),
                    conditions: vec![var("w"), var("_div_z")],
                },
                HirComprehension {
                    target: "y".to_string(),
                    iter: Box::new(HirExpr::Tuple(vec![var("x"), var("_div_y")])),
                    conditions: vec![var("x"), var("y"), var("_div_z")],
                },
            ],
        }
    );

    let mut set_comp = HirExpr::SetComp {
        element: Box::new(HirExpr::Tuple(vec![var("x"), var("z")])),
        generators: vec![HirComprehension {
            target: "x".to_string(),
            iter: Box::new(var("x")),
            conditions: vec![],
        }],
    };
    rename_expr(&mut set_comp, &ren);
    assert_eq!(
        set_comp,
        HirExpr::SetComp {
            element: Box::new(HirExpr::Tuple(vec![var("x"), var("_div_z")])),
            generators: vec![HirComprehension {
                target: "x".to_string(),
                iter: Box::new(var("_div_x")),
                conditions: vec![],
            }],
        }
    );

    let mut dict_comp = HirExpr::DictComp {
        key: Box::new(var("x")),
        value: Box::new(HirExpr::Tuple(vec![var("x"), var("z")])),
        generators: vec![HirComprehension {
            target: "x".to_string(),
            iter: Box::new(var("y")),
            conditions: vec![],
        }],
    };
    rename_expr(&mut dict_comp, &ren);
    assert_eq!(
        dict_comp,
        HirExpr::DictComp {
            key: Box::new(var("x")),
            value: Box::new(HirExpr::Tuple(vec![var("x"), var("_div_z")])),
            generators: vec![HirComprehension {
                target: "x".to_string(),
                iter: Box::new(var("_div_y")),
                conditions: vec![],
            }],
        }
    );

    let mut gen_exp = HirExpr::GeneratorExp {
        element: Box::new(HirExpr::Tuple(vec![var("x"), var("z")])),
        generators: vec![HirComprehension {
            target: "x".to_string(),
            iter: Box::new(var("x")),
            conditions: vec![],
        }],
    };
    rename_expr(&mut gen_exp, &ren);
    assert_eq!(
        gen_exp,
        HirExpr::GeneratorExp {
            element: Box::new(HirExpr::Tuple(vec![var("x"), var("_div_z")])),
            generators: vec![HirComprehension {
                target: "x".to_string(),
                iter: Box::new(var("_div_x")),
                conditions: vec![],
            }],
        }
    );

    let mut sort = HirExpr::SortByKey {
        iterable: Box::new(var("x")),
        key_params: vec!["x".to_string()],
        key_body: Box::new(HirExpr::Binary {
            op: BinOp::Add,
            left: Box::new(var("x")),
            right: Box::new(var("y")),
        }),
        reverse_expr: Some(Box::new(var("x"))),
    };
    rename_expr(&mut sort, &ren);
    assert_eq!(
        sort,
        HirExpr::SortByKey {
            iterable: Box::new(var("_div_x")),
            key_params: vec!["x".to_string()],
            key_body: Box::new(HirExpr::Binary {
                op: BinOp::Add,
                left: Box::new(var("x")),
                right: Box::new(var("_div_y")),
            }),
            reverse_expr: Some(Box::new(var("_div_x"))),
        }
    );
}

#[test]
fn rename_expr_renames_named_expr_target_and_call_func() {
    let ren = HashMap::from([
        ("f".to_string(), "_div_f".to_string()),
        ("x".to_string(), "_div_x".to_string()),
        ("y".to_string(), "_div_y".to_string()),
        ("k".to_string(), "_div_k".to_string()),
    ]);

    let mut walrus = HirExpr::NamedExpr { target: "x".to_string(), value: Box::new(var("y")) };
    rename_expr(&mut walrus, &ren);
    assert_eq!(
        walrus,
        HirExpr::NamedExpr { target: "_div_x".to_string(), value: Box::new(var("_div_y")) }
    );

    let mut walrus_keep =
        HirExpr::NamedExpr { target: "keep".to_string(), value: Box::new(var("x")) };
    rename_expr(&mut walrus_keep, &ren);
    assert_eq!(
        walrus_keep,
        HirExpr::NamedExpr { target: "keep".to_string(), value: Box::new(var("_div_x")) }
    );

    let mut call = HirExpr::Call {
        func: "f".to_string(),
        args: vec![var("x")],
        kwargs: vec![("k".to_string(), var("y"))],
    };
    rename_expr(&mut call, &ren);
    assert_eq!(
        call,
        HirExpr::Call {
            func: "_div_f".to_string(),
            args: vec![var("_div_x")],
            kwargs: vec![("k".to_string(), var("_div_y"))],
        }
    );

    let mut call_keep =
        HirExpr::Call { func: "keep".to_string(), args: vec![var("x")], kwargs: vec![] };
    rename_expr(&mut call_keep, &ren);
    assert_eq!(
        call_keep,
        HirExpr::Call { func: "keep".to_string(), args: vec![var("_div_x")], kwargs: vec![] }
    );
}
