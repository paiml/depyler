use super::{
    convert_aug_op, convert_binop, convert_body, convert_cmpop, convert_unaryop,
    extract_assign_target,
};
use crate::hir::*;
use anyhow::{bail, Result};
use rustpython_ast::{self as ast};

#[cfg(test)]
#[path = "converters_tests.rs"]
mod tests;

/// Statement converter to reduce complexity
///
/// # Examples
///
/// ```rust,ignore
/// use depyler_core::ast_bridge::converters::StmtConverter;
/// use rustpython_parser::Parse;
///
/// let stmt = rustpython_parser::parse("x = 42", rustpython_parser::Mode::Module, "<test>").unwrap();
/// // Convert the first statement
/// let hir_stmt = StmtConverter::convert(stmt).unwrap();
/// ```
pub struct StmtConverter;

impl StmtConverter {
    pub fn convert(stmt: ast::Stmt) -> Result<HirStmt> {
        contract_pre_statement_equivalence!();
        match stmt {
            ast::Stmt::Assign(a) => Self::convert_assign(a),
            ast::Stmt::AnnAssign(a) => Self::convert_ann_assign(a),
            ast::Stmt::AugAssign(a) => Self::convert_aug_assign(a),
            ast::Stmt::Return(r) => Self::convert_return(r),
            ast::Stmt::If(i) => Self::convert_if(i),
            ast::Stmt::While(w) => Self::convert_while(w),
            ast::Stmt::For(f) => Self::convert_for(f),
            ast::Stmt::Expr(e) => Self::convert_expr_stmt(e),
            ast::Stmt::Raise(r) => Self::convert_raise(r),
            ast::Stmt::Break(b) => Self::convert_break(b),
            ast::Stmt::Continue(c) => Self::convert_continue(c),
            ast::Stmt::With(w) => Self::convert_with(w),
            ast::Stmt::Try(t) => Self::convert_try(t),
            ast::Stmt::Assert(a) => Self::convert_assert(a),
            ast::Stmt::Pass(_) => Self::convert_pass(),
            ast::Stmt::FunctionDef(f) => Self::convert_nested_function_def(f),
            ast::Stmt::ClassDef(_) => bail!("Statement type not yet supported: ClassDef (classes)"),
            // DEPYLER-0595: Handle Delete as drop hint (no-op in most cases)
            ast::Stmt::Delete(_) => Ok(HirStmt::Pass),
            // DEPYLER-0595: Imports inside functions - skip (module-level handles them)
            ast::Stmt::Import(_) => Ok(HirStmt::Pass),
            ast::Stmt::ImportFrom(_) => Ok(HirStmt::Pass),
            ast::Stmt::Global(_) => bail!("Statement type not yet supported: Global"),
            ast::Stmt::Nonlocal(_) => bail!("Statement type not yet supported: Nonlocal"),
            ast::Stmt::Match(_) => bail!("Statement type not yet supported: Match"),
            ast::Stmt::AsyncFunctionDef(_) => {
                bail!("Statement type not yet supported: AsyncFunctionDef")
            }
            ast::Stmt::AsyncFor(f) => Self::convert_async_for(f),
            ast::Stmt::AsyncWith(w) => Self::convert_async_with(w),
            _ => bail!("Statement type not yet supported: unknown"),
        }
    }

    fn convert_assign(a: ast::StmtAssign) -> Result<HirStmt> {
        let value = super::convert_expr(*a.value)?;

        // DEPYLER-0614: Handle Python chained assignment (i = j = 0)
        // Convert to multiple assignments in reverse order (Python semantics)
        if a.targets.len() == 1 {
            // Single target - simple case
            let target = extract_assign_target(&a.targets[0])?;
            Ok(HirStmt::Assign { target, value, type_annotation: None })
        } else {
            // Multiple targets: i = j = 0 becomes Block([j = 0, i = j])
            // For simple values (literals), we can assign the same value to each
            // For complex expressions, we assign to last target, then copy to others
            let mut stmts = Vec::with_capacity(a.targets.len());

            // Assign to each target from right to left (last gets the value first)
            for target_expr in a.targets.iter().rev() {
                let target = extract_assign_target(target_expr)?;
                stmts.push(HirStmt::Assign { target, value: value.clone(), type_annotation: None });
            }

            // Reverse to get left-to-right order for Rust emission
            stmts.reverse();
            Ok(HirStmt::Block(stmts))
        }
    }

    fn convert_ann_assign(a: ast::StmtAnnAssign) -> Result<HirStmt> {
        let target = extract_assign_target(&a.target)?;
        let value = if let Some(v) = a.value {
            super::convert_expr(*v)?
        } else {
            bail!("Annotated assignment without value not supported")
        };

        // Extract type annotation
        let type_annotation =
            Some(super::type_extraction::TypeExtractor::extract_type(&a.annotation)?);

        Ok(HirStmt::Assign { target, value, type_annotation })
    }

    fn convert_return(r: ast::StmtReturn) -> Result<HirStmt> {
        let value = r.value.map(|v| super::convert_expr(*v)).transpose()?;
        Ok(HirStmt::Return(value))
    }

    fn convert_if(i: ast::StmtIf) -> Result<HirStmt> {
        let condition = super::convert_expr(*i.test)?;
        let then_body = convert_body(i.body)?;
        let else_body = if i.orelse.is_empty() { None } else { Some(convert_body(i.orelse)?) };
        Ok(HirStmt::If { condition, then_body, else_body })
    }

    fn convert_while(w: ast::StmtWhile) -> Result<HirStmt> {
        // DEPYLER-0383: Detect walrus operator (NamedExpr) in while condition
        // Python: while chunk := f.read(8192):
        // Rust: loop { let chunk = f.read(8192); if chunk.is_empty() { break; } ... }
        if let ast::Expr::NamedExpr(named) = *w.test {
            // Extract variable name from target
            let var_name = if let ast::Expr::Name(n) = *named.target {
                n.id.to_string()
            } else {
                bail!("Walrus operator target must be a simple variable name");
            };

            // Convert the value expression
            let value_expr = super::convert_expr(*named.value)?;

            // Convert the body
            let body = convert_body(w.body)?;

            // Prepend the assignment and truthiness check to the body
            // loop { let var = expr; if !truthiness { break; } ...body... }
            let assign = HirStmt::Assign {
                target: AssignTarget::Symbol(var_name.clone()),
                value: value_expr.clone(),
                type_annotation: None,
            };

            // Create truthiness check: if chunk.is_empty() { break; }
            // For now, use simple .is_empty() check (works for Vec, String)
            let truthiness_check = HirStmt::If {
                condition: HirExpr::MethodCall {
                    object: Box::new(HirExpr::Var(var_name.clone())),
                    method: "is_empty".to_string(),
                    args: vec![],
                    kwargs: vec![],
                },
                then_body: vec![HirStmt::Break { label: None }],
                else_body: None,
            };

            // Prepend assignment and check to body
            let mut loop_body = vec![assign, truthiness_check];
            loop_body.extend(body);

            // Convert to While(true) { ... } which is equivalent to loop { ... }
            return Ok(HirStmt::While {
                condition: HirExpr::Literal(crate::hir::Literal::Bool(true)),
                body: loop_body,
            });
        }

        let condition = super::convert_expr(*w.test)?;
        let body = convert_body(w.body)?;
        Ok(HirStmt::While { condition, body })
    }

    fn convert_for(f: ast::StmtFor) -> Result<HirStmt> {
        let target = extract_assign_target(&f.target)?;
        let iter = super::convert_expr(*f.iter)?;
        let body = convert_body(f.body)?;
        Ok(HirStmt::For { target, iter, body })
    }

    fn convert_expr_stmt(e: ast::StmtExpr) -> Result<HirStmt> {
        let expr = super::convert_expr(*e.value)?;
        Ok(HirStmt::Expr(expr))
    }

    fn convert_aug_assign(a: ast::StmtAugAssign) -> Result<HirStmt> {
        let target = extract_assign_target(&a.target)?;
        let op = convert_aug_op(&a.op)?;

        // Convert the target to an expression for the left side of the binary op
        let left = match &target {
            AssignTarget::Symbol(s) => Box::new(HirExpr::Var(s.clone())),
            AssignTarget::Attribute { value, attr } => {
                Box::new(HirExpr::Attribute { value: value.clone(), attr: attr.clone() })
            }
            AssignTarget::Index { base, index } => {
                Box::new(HirExpr::Index { base: base.clone(), index: index.clone() })
            }
            _ => bail!("Augmented assignment not supported for this target type"),
        };

        let right = Box::new(super::convert_expr(*a.value)?);
        let value = HirExpr::Binary { op, left, right };
        Ok(HirStmt::Assign { target, value, type_annotation: None })
    }

    fn convert_raise(r: ast::StmtRaise) -> Result<HirStmt> {
        let exception = r.exc.map(|e| super::convert_expr(*e)).transpose()?;
        let cause = r.cause.map(|c| super::convert_expr(*c)).transpose()?;
        Ok(HirStmt::Raise { exception, cause })
    }

    fn convert_break(_b: ast::StmtBreak) -> Result<HirStmt> {
        // Python's AST doesn't support labeled break directly
        // Labels are handled at a higher level with loop naming
        Ok(HirStmt::Break { label: None })
    }

    fn convert_continue(_c: ast::StmtContinue) -> Result<HirStmt> {
        // Python's AST doesn't support labeled continue directly
        // Labels are handled at a higher level with loop naming
        Ok(HirStmt::Continue { label: None })
    }

    fn convert_with(w: ast::StmtWith) -> Result<HirStmt> {
        contract_pre_drop_safety!();
        // Handle multiple context managers by recursive nesting:
        // `with A as a, B as b: body` becomes `with A as a: with B as b: body`
        if w.items.is_empty() {
            bail!("Empty with statement");
        }

        // Convert items to a Vec we can consume
        let items: Vec<_> = w.items.into_iter().collect();
        let body_stmts = w.body;

        // Build nested With from inside out (last item wraps the body)
        Self::build_nested_with(items, body_stmts, false)
    }

    /// DEPYLER-0188: Convert async with statement
    fn convert_async_with(w: ast::StmtAsyncWith) -> Result<HirStmt> {
        // Handle multiple context managers by recursive nesting
        if w.items.is_empty() {
            bail!("Empty async with statement");
        }

        // Convert items to a Vec we can consume
        let items: Vec<_> = w.items.into_iter().collect();
        let body_stmts = w.body;

        // Build nested With from inside out (last item wraps the body) with is_async=true
        Self::build_nested_with(items, body_stmts, true)
    }

    /// DEPYLER-0188: Convert async for statement
    fn convert_async_for(f: ast::StmtAsyncFor) -> Result<HirStmt> {
        let target = extract_assign_target(&f.target)?;
        let iter = super::convert_expr(*f.iter)?;
        let body = convert_body(f.body)?;
        // For async for, we wrap the iterator in an Await expression
        // Python: async for x in async_iter: ...
        // The async iteration is handled by awaiting each __anext__() call
        Ok(HirStmt::For { target, iter, body })
    }

    /// Helper to build nested With statements from multiple context managers
    fn build_nested_with(
        mut items: Vec<ast::WithItem>,
        body_stmts: Vec<ast::Stmt>,
        is_async: bool,
    ) -> Result<HirStmt> {
        // Take the first item
        let item = items.remove(0);
        let context = super::convert_expr(item.context_expr)?;

        // Extract optional target variable
        let target = item.optional_vars.as_ref().and_then(|vars| {
            match vars.as_ref() {
                ast::Expr::Name(n) => Some(n.id.to_string()),
                _ => None, // Complex targets not supported yet
            }
        });

        // Determine body: if more items, recurse; otherwise use original body
        let body = if items.is_empty() {
            // Base case: no more context managers, use the original body
            body_stmts.into_iter().map(super::convert_stmt).collect::<Result<Vec<_>>>()?
        } else {
            // Recursive case: wrap remaining items
            let inner_with = Self::build_nested_with(items, body_stmts, is_async)?;
            vec![inner_with]
        };

        Ok(HirStmt::With { context, target, body, is_async })
    }

    fn convert_try(t: ast::StmtTry) -> Result<HirStmt> {
        let body = convert_body(t.body)?;

        let mut handlers = Vec::new();
        for handler in t.handlers {
            // Extract the ExceptHandlerExceptHandler from the enum
            let ast::ExceptHandler::ExceptHandler(h) = handler;

            let exception_type = h.type_.as_ref().map(|t| {
                match t.as_ref() {
                    ast::Expr::Name(n) => n.id.to_string(),
                    _ => "Exception".to_string(), // Default to generic exception
                }
            });

            let name = h.name.as_ref().map(|id| id.to_string());
            let handler_body = convert_body(h.body)?;

            handlers.push(crate::hir::ExceptHandler { exception_type, name, body: handler_body });
        }

        let orelse = if t.orelse.is_empty() { None } else { Some(convert_body(t.orelse)?) };

        let finalbody =
            if t.finalbody.is_empty() { None } else { Some(convert_body(t.finalbody)?) };

        Ok(HirStmt::Try { body, handlers, orelse, finalbody })
    }

    fn convert_assert(a: ast::StmtAssert) -> Result<HirStmt> {
        let test = super::convert_expr(*a.test)?;
        let msg = a.msg.map(|m| super::convert_expr(*m)).transpose()?;
        Ok(HirStmt::Assert { test, msg })
    }

    fn convert_pass() -> Result<HirStmt> {
        Ok(HirStmt::Pass)
    }

    /// Convert nested function definition (inner functions)
    ///
    /// DEPYLER-0427: Support for Python nested functions
    /// Converts nested function definitions to Rust inner functions
    fn convert_nested_function_def(func: ast::StmtFunctionDef) -> Result<HirStmt> {
        let name = func.name.to_string();
        let params = convert_nested_function_params(&func.args)?;
        let ret_type = super::type_extraction::TypeExtractor::extract_return_type(&func.returns)?;

        // Extract docstring and filter it from the body
        let (docstring, body) = extract_nested_function_body(func.body)?;

        Ok(HirStmt::FunctionDef {
            name,
            params: Box::new(params.into()),
            ret_type,
            body,
            docstring,
        })
    }
}

/// Expression converter to reduce complexity
///
/// # Examples
///
/// ```rust,ignore
/// use depyler_core::ast_bridge::converters::ExprConverter;
/// use rustpython_parser::Parse;
/// use rustpython_ast::Expr;
///
/// let expr = Expr::parse("42", "<test>").unwrap();
/// let hir_expr = ExprConverter::convert(expr).unwrap();
/// ```
pub struct ExprConverter;

impl ExprConverter {
    pub fn convert(expr: ast::Expr) -> Result<HirExpr> {
        contract_pre_expression_equivalence!();
        match expr {
            ast::Expr::Constant(c) => Self::convert_constant(c),
            ast::Expr::Name(n) => Self::convert_name(n),
            ast::Expr::BinOp(b) => Self::convert_binop_expr(b),
            ast::Expr::UnaryOp(u) => Self::convert_unaryop_expr(u),
            ast::Expr::BoolOp(b) => Self::convert_boolop(b),
            ast::Expr::Call(c) => Self::convert_call(c),
            ast::Expr::Subscript(s) => Self::convert_subscript(s),
            ast::Expr::List(l) => Self::convert_list(l),
            ast::Expr::Dict(d) => Self::convert_dict(d),
            ast::Expr::Tuple(t) => Self::convert_tuple(t),
            ast::Expr::Compare(c) => Self::convert_compare(c),
            ast::Expr::ListComp(lc) => Self::convert_list_comp(lc),
            ast::Expr::SetComp(sc) => Self::convert_set_comp(sc),
            ast::Expr::DictComp(dc) => Self::convert_dict_comp(dc),
            ast::Expr::GeneratorExp(ge) => Self::convert_generator_exp(ge),
            ast::Expr::Lambda(l) => Self::convert_lambda(l),
            ast::Expr::Set(s) => Self::convert_set(s),
            ast::Expr::Attribute(a) => Self::convert_attribute(a),
            ast::Expr::Await(a) => Self::convert_await(a),
            ast::Expr::Yield(y) => Self::convert_yield(y),
            ast::Expr::JoinedStr(js) => Self::convert_fstring(js),
            ast::Expr::IfExp(i) => Self::convert_ifexp(i),
            // DEPYLER-0382: Handle starred expressions (e.g., *args in function calls)
            // When used as a regular argument, just unwrap and pass the inner expression
            ast::Expr::Starred(s) => Self::convert(*s.value),
            // DEPYLER-0188: Walrus operator (assignment expression)
            // Python: (n := len(text)) evaluates to len(text) and assigns to n
            ast::Expr::NamedExpr(ne) => Self::convert_named_expr(ne),
            _ => bail!("Expression type not yet supported"),
        }
    }

    fn convert_constant(c: ast::ExprConstant) -> Result<HirExpr> {
        let lit = match &c.value {
            ast::Constant::Int(i) => {
                // Convert BigInt to i64, with overflow handling
                let int_val = i.try_into().unwrap_or(0i64);
                Literal::Int(int_val)
            }
            ast::Constant::Float(f) => Literal::Float(*f),
            ast::Constant::Str(s) => Literal::String(s.to_string()),
            ast::Constant::Bytes(b) => Literal::Bytes(b.clone()),
            ast::Constant::Bool(b) => Literal::Bool(*b),
            ast::Constant::None => Literal::None,
            // DEPYLER-0188: Ellipsis as expression (... in abstract methods, stub bodies)
            // Maps to Unit type - generates () or unimplemented marker depending on context
            ast::Constant::Ellipsis => return Ok(HirExpr::Literal(Literal::None)),
            _ => bail!("Unsupported constant type"),
        };
        Ok(HirExpr::Literal(lit))
    }

    fn convert_name(n: ast::ExprName) -> Result<HirExpr> {
        Ok(HirExpr::Var(n.id.to_string()))
    }

    fn convert_binop_expr(b: ast::ExprBinOp) -> Result<HirExpr> {
        contract_pre_numeric_semantics!();
        let op = convert_binop(&b.op)?;
        let left = Box::new(Self::convert(*b.left)?);
        let right = Box::new(Self::convert(*b.right)?);
        Ok(HirExpr::Binary { op, left, right })
    }

    fn convert_unaryop_expr(u: ast::ExprUnaryOp) -> Result<HirExpr> {
        let op = convert_unaryop(&u.op)?;
        let operand = Box::new(Self::convert(*u.operand)?);
        Ok(HirExpr::Unary { op, operand })
    }

    fn convert_call(c: ast::ExprCall) -> Result<HirExpr> {
        if let Some(sorted) = Self::try_convert_sorted_call(&c)? {
            return Ok(sorted);
        }
        if let Some(starred) = Self::try_convert_starred_call(&c)? {
            return Ok(starred);
        }

        let args = c.args.into_iter().map(Self::convert).collect::<Result<Vec<_>>>()?;
        let kwargs = Self::extract_call_kwargs(c.keywords);

        match &*c.func {
            ast::Expr::Name(n) => Ok(HirExpr::Call { func: n.id.to_string(), args, kwargs }),
            ast::Expr::Attribute(attr) => {
                let object = Box::new(Self::convert(*attr.value.clone())?);
                Ok(HirExpr::MethodCall { object, method: attr.attr.to_string(), args, kwargs })
            }
            ast::Expr::Subscript(subscript) => {
                let callee = Box::new(Self::convert_subscript(subscript.clone())?);
                Ok(HirExpr::DynamicCall { callee, args, kwargs })
            }
            _ => bail!("Unsupported function call type: {:?}", c.func),
        }
    }

    fn try_convert_sorted_call(c: &ast::ExprCall) -> Result<Option<HirExpr>> {
        let is_sorted = matches!(&*c.func, ast::Expr::Name(n) if n.id.as_str() == "sorted");
        if !is_sorted || c.keywords.is_empty() {
            return Ok(None);
        }

        let mut key_lambda = None;
        let mut reverse_expr: Option<Box<HirExpr>> = None;
        for keyword in &c.keywords {
            match keyword.arg.as_deref() {
                Some("key") => match &keyword.value {
                    ast::Expr::Lambda(lambda) => key_lambda = Some(lambda.clone()),
                    _ => bail!("sorted() key parameter must be a lambda"),
                },
                Some("reverse") => {
                    reverse_expr = Some(Box::new(Self::convert(keyword.value.clone())?));
                }
                _ => {}
            }
        }

        if key_lambda.is_none() && reverse_expr.is_none() {
            return Ok(None);
        }
        if c.args.is_empty() {
            bail!("sorted() requires at least one argument");
        }
        let iterable = Box::new(Self::convert(c.args[0].clone())?);
        let (key_params, key_body) = match key_lambda {
            Some(lambda) => (
                lambda.args.args.iter().map(|arg| arg.def.arg.to_string()).collect(),
                Box::new(Self::convert(*lambda.body.clone())?),
            ),
            None => (vec!["x".to_string()], Box::new(HirExpr::Var("x".to_string()))),
        };
        Ok(Some(HirExpr::SortByKey { iterable, key_params, key_body, reverse_expr }))
    }

    fn try_convert_starred_call(c: &ast::ExprCall) -> Result<Option<HirExpr>> {
        let starred = c.args.iter().find_map(|arg| match arg {
            ast::Expr::Starred(s) => Some(s),
            _ => None,
        });
        let Some(starred) = starred else {
            return Ok(None);
        };

        if Self::is_os_path_join(&c.func) {
            let parts_expr = Self::convert(*starred.value.clone())?;
            return Ok(Some(HirExpr::Call {
                func: "__os_path_join_starred".to_string(),
                args: vec![parts_expr],
                kwargs: vec![],
            }));
        }
        if matches!(&*c.func, ast::Expr::Name(n) if n.id.as_str() == "print") {
            let items_expr = Self::convert(*starred.value.clone())?;
            return Ok(Some(HirExpr::Call {
                func: "__print_starred".to_string(),
                args: vec![items_expr],
                kwargs: vec![],
            }));
        }
        Ok(None)
    }

    fn is_os_path_join(func: &ast::Expr) -> bool {
        let ast::Expr::Attribute(attr) = func else {
            return false;
        };
        let ast::Expr::Attribute(inner) = &*attr.value else {
            return false;
        };
        let ast::Expr::Name(module) = &*inner.value else {
            return false;
        };
        module.id.as_str() == "os" && inner.attr.as_str() == "path" && attr.attr.as_str() == "join"
    }

    fn extract_call_kwargs(keywords: Vec<ast::Keyword>) -> Vec<(String, HirExpr)> {
        keywords
            .into_iter()
            .filter_map(|kw| {
                let arg_name = kw.arg?;
                let value = Self::convert(kw.value).ok()?;
                Some((arg_name.to_string(), value))
            })
            .collect()
    }

    fn convert_subscript(s: ast::ExprSubscript) -> Result<HirExpr> {
        contract_pre_bounds_safety!();
        let base = Box::new(Self::convert(*s.value)?);

        // Check if the slice is actually a slice expression or a simple index
        match s.slice.as_ref() {
            ast::Expr::Slice(slice_expr) => {
                // Convert slice expression
                let start = slice_expr
                    .lower
                    .as_ref()
                    .map(|e| Self::convert(e.as_ref().clone()))
                    .transpose()?
                    .map(Box::new);
                let stop = slice_expr
                    .upper
                    .as_ref()
                    .map(|e| Self::convert(e.as_ref().clone()))
                    .transpose()?
                    .map(Box::new);
                let step = slice_expr
                    .step
                    .as_ref()
                    .map(|e| Self::convert(e.as_ref().clone()))
                    .transpose()?
                    .map(Box::new);

                Ok(HirExpr::Slice { base, start, stop, step })
            }
            _ => {
                // Regular indexing
                let index = Box::new(Self::convert(*s.slice)?);
                Ok(HirExpr::Index { base, index })
            }
        }
    }

    fn convert_list(l: ast::ExprList) -> Result<HirExpr> {
        let elts = l.elts.into_iter().map(Self::convert).collect::<Result<Vec<_>>>()?;
        Ok(HirExpr::List(elts))
    }

    fn convert_dict(d: ast::ExprDict) -> Result<HirExpr> {
        let mut items = Vec::new();
        for (k, v) in d.keys.into_iter().zip(d.values.into_iter()) {
            if let Some(key) = k {
                let key_expr = Self::convert(key)?;
                let val_expr = Self::convert(v)?;
                items.push((key_expr, val_expr));
            } else {
                bail!("Dict unpacking not supported");
            }
        }
        Ok(HirExpr::Dict(items))
    }

    fn convert_tuple(t: ast::ExprTuple) -> Result<HirExpr> {
        let elts = t.elts.into_iter().map(Self::convert).collect::<Result<Vec<_>>>()?;
        Ok(HirExpr::Tuple(elts))
    }

    fn convert_boolop(b: ast::ExprBoolOp) -> Result<HirExpr> {
        // Convert boolean operations (and, or) to binary operations
        if b.values.len() < 2 {
            bail!("BoolOp must have at least 2 values");
        }

        // Convert the operator
        let op = match b.op {
            ast::BoolOp::And => BinOp::And,
            ast::BoolOp::Or => BinOp::Or,
        };

        // Convert values and chain them left-to-right
        let mut result = Self::convert(b.values[0].clone())?;
        for value in b.values.iter().skip(1) {
            let right = Self::convert(value.clone())?;
            result = HirExpr::Binary { op, left: Box::new(result), right: Box::new(right) };
        }

        Ok(result)
    }

    fn convert_compare(c: ast::ExprCompare) -> Result<HirExpr> {
        if c.ops.is_empty() || c.comparators.is_empty() {
            bail!("Compare expression must have at least one operator and comparator");
        }
        if let Some(identity) = Self::try_convert_identity_compare(&c)? {
            return Ok(identity);
        }

        let mut left_expr = *c.left;
        let mut comparisons = Vec::new();
        for (op, comparator) in c.ops.iter().zip(c.comparators.iter()) {
            let op_hir = convert_cmpop(op)?;
            let left_hir = Box::new(Self::convert(left_expr)?);
            let right_hir = Box::new(Self::convert(comparator.clone())?);
            comparisons.push(HirExpr::Binary { op: op_hir, left: left_hir, right: right_hir });
            left_expr = comparator.clone();
        }

        let mut iter = comparisons.into_iter();
        let mut result = iter.next().expect("checked non-empty comparisons");
        for comparison in iter {
            result = HirExpr::Binary {
                op: BinOp::And,
                left: Box::new(result),
                right: Box::new(comparison),
            };
        }
        Ok(result)
    }

    fn try_convert_identity_compare(c: &ast::ExprCompare) -> Result<Option<HirExpr>> {
        if c.ops.len() != 1 || c.comparators.len() != 1 {
            return Ok(None);
        }
        let is_positive = match c.ops[0] {
            ast::CmpOp::Is => true,
            ast::CmpOp::IsNot => false,
            _ => return Ok(None),
        };
        let ast::Expr::Constant(cons) = &c.comparators[0] else {
            return Ok(None);
        };
        match &cons.value {
            ast::Constant::None => {
                let object = Box::new(Self::convert(c.left.as_ref().clone())?);
                let method = if is_positive { "is_none" } else { "is_some" }.to_string();
                Ok(Some(HirExpr::MethodCall { object, method, args: vec![], kwargs: vec![] }))
            }
            ast::Constant::Bool(_) => {
                let left = Box::new(Self::convert(c.left.as_ref().clone())?);
                let right = Box::new(Self::convert(c.comparators[0].clone())?);
                let op = if is_positive { BinOp::Eq } else { BinOp::NotEq };
                Ok(Some(HirExpr::Binary { op, left, right }))
            }
            _ => Ok(None),
        }
    }

    fn convert_list_comp(lc: ast::ExprListComp) -> Result<HirExpr> {
        contract_pre_comprehension_equivalence!();
        // DEPYLER-0504: Support multiple generators (flattened comprehensions)
        // Convert element expression
        let element = Box::new(Self::convert(*lc.elt)?);

        // Convert all generators (support multiple for clauses)
        let mut generators = Vec::new();
        for gen in lc.generators {
            // Extract target variable(s)
            let target = match &gen.target {
                ast::Expr::Name(n) => n.id.to_string(),
                ast::Expr::Tuple(t) => {
                    // For tuple unpacking like: (i, j) in ...
                    let names: Vec<String> = t
                        .elts
                        .iter()
                        .filter_map(|e| {
                            if let ast::Expr::Name(n) = e {
                                Some(n.id.to_string())
                            } else {
                                None
                            }
                        })
                        .collect();
                    if names.is_empty() {
                        bail!("Complex tuple unpacking in list comprehension not yet supported");
                    }
                    format!("({})", names.join(", "))
                }
                _ => bail!("Complex comprehension targets not yet supported"),
            };

            // Convert iterator expression
            let iter = Box::new(Self::convert(gen.iter.clone())?);

            // Convert all conditions (if clauses)
            let conditions: Vec<HirExpr> = gen
                .ifs
                .iter()
                .map(|if_expr| Self::convert(if_expr.clone()))
                .collect::<Result<Vec<_>>>()?;

            generators.push(crate::hir::HirComprehension { target, iter, conditions });
        }

        Ok(HirExpr::ListComp { element, generators })
    }

    fn convert_set_comp(sc: ast::ExprSetComp) -> Result<HirExpr> {
        // DEPYLER-0504: Support multiple generators (flattened comprehensions)
        // Convert element expression
        let element = Box::new(Self::convert(*sc.elt)?);

        // Convert all generators (support multiple for clauses)
        let mut generators = Vec::new();
        for gen in sc.generators {
            // Extract target variable(s)
            let target = match &gen.target {
                ast::Expr::Name(n) => n.id.to_string(),
                ast::Expr::Tuple(t) => {
                    // For tuple unpacking like: (i, j) in ...
                    let names: Vec<String> = t
                        .elts
                        .iter()
                        .filter_map(|e| {
                            if let ast::Expr::Name(n) = e {
                                Some(n.id.to_string())
                            } else {
                                None
                            }
                        })
                        .collect();
                    if names.is_empty() {
                        bail!("Complex tuple unpacking in set comprehension not yet supported");
                    }
                    format!("({})", names.join(", "))
                }
                _ => bail!("Complex comprehension targets not yet supported"),
            };

            // Convert iterator expression
            let iter = Box::new(Self::convert(gen.iter.clone())?);

            // Convert all conditions (if clauses)
            let conditions: Vec<HirExpr> = gen
                .ifs
                .iter()
                .map(|if_expr| Self::convert(if_expr.clone()))
                .collect::<Result<Vec<_>>>()?;

            generators.push(crate::hir::HirComprehension { target, iter, conditions });
        }

        Ok(HirExpr::SetComp { element, generators })
    }

    fn convert_dict_comp(dc: ast::ExprDictComp) -> Result<HirExpr> {
        // DEPYLER-0504: Support multiple generators (flattened comprehensions)
        // Convert key and value expressions
        let key = Box::new(Self::convert(*dc.key)?);
        let value = Box::new(Self::convert(*dc.value)?);

        // Convert all generators (support multiple for clauses)
        let mut generators = Vec::new();
        for gen in dc.generators {
            // Extract target variable(s)
            let target = match &gen.target {
                ast::Expr::Name(n) => n.id.to_string(),
                ast::Expr::Tuple(t) => {
                    // For tuple unpacking like: (i, j) in ...
                    let names: Vec<String> = t
                        .elts
                        .iter()
                        .filter_map(|e| {
                            if let ast::Expr::Name(n) = e {
                                Some(n.id.to_string())
                            } else {
                                None
                            }
                        })
                        .collect();
                    if names.is_empty() {
                        bail!("Complex tuple unpacking in dict comprehension not yet supported");
                    }
                    format!("({})", names.join(", "))
                }
                _ => bail!("Complex comprehension targets not yet supported"),
            };

            // Convert iterator expression
            let iter = Box::new(Self::convert(gen.iter.clone())?);

            // Convert all conditions (if clauses)
            let conditions: Vec<HirExpr> = gen
                .ifs
                .iter()
                .map(|if_expr| Self::convert(if_expr.clone()))
                .collect::<Result<Vec<_>>>()?;

            generators.push(crate::hir::HirComprehension { target, iter, conditions });
        }

        Ok(HirExpr::DictComp { key, value, generators })
    }

    fn convert_generator_exp(ge: ast::ExprGeneratorExp) -> Result<HirExpr> {
        // Convert element expression
        let element = Box::new(Self::convert(*ge.elt)?);

        // Convert all generators (support nested)
        let mut generators = Vec::new();
        for gen in ge.generators {
            // Extract target variable(s)
            let target = match &gen.target {
                ast::Expr::Name(n) => n.id.to_string(),
                ast::Expr::Tuple(t) => {
                    // For tuple unpacking like: (x, y) in zip(a, b)
                    // Extract all names and join with commas (simplified for now)
                    let names: Vec<String> = t
                        .elts
                        .iter()
                        .filter_map(|e| {
                            if let ast::Expr::Name(n) = e {
                                Some(n.id.to_string())
                            } else {
                                None
                            }
                        })
                        .collect();
                    if names.is_empty() {
                        bail!("Complex tuple unpacking in generator expression not yet supported");
                    }
                    // Join with comma for tuple targets
                    format!("({})", names.join(", "))
                }
                _ => bail!("Complex generator targets not yet supported"),
            };

            // Convert iterator expression
            let iter = Box::new(Self::convert(gen.iter.clone())?);

            // Convert all conditions
            let conditions: Vec<crate::hir::HirExpr> = gen
                .ifs
                .iter()
                .map(|if_expr| Self::convert(if_expr.clone()))
                .collect::<Result<Vec<_>>>()?;

            generators.push(crate::hir::HirComprehension { target, iter, conditions });
        }

        Ok(HirExpr::GeneratorExp { element, generators })
    }

    fn convert_lambda(l: ast::ExprLambda) -> Result<HirExpr> {
        // Extract parameter names
        let params: Vec<String> = l.args.args.iter().map(|arg| arg.def.arg.to_string()).collect();

        // Convert body expression
        let body = Box::new(super::convert_expr(*l.body)?);

        Ok(HirExpr::Lambda { params, body })
    }

    fn convert_set(s: ast::ExprSet) -> Result<HirExpr> {
        let elems = s.elts.into_iter().map(super::convert_expr).collect::<Result<Vec<_>>>()?;
        Ok(HirExpr::Set(elems))
    }

    fn convert_attribute(a: ast::ExprAttribute) -> Result<HirExpr> {
        let value = Box::new(Self::convert(*a.value)?);
        let attr = a.attr.to_string();
        Ok(HirExpr::Attribute { value, attr })
    }

    fn convert_await(a: ast::ExprAwait) -> Result<HirExpr> {
        let value = Box::new(Self::convert(*a.value)?);
        Ok(HirExpr::Await { value })
    }

    fn convert_yield(y: ast::ExprYield) -> Result<HirExpr> {
        let value = y.value.map(|v| Self::convert(*v)).transpose()?.map(Box::new);
        Ok(HirExpr::Yield { value })
    }

    fn convert_fstring(js: ast::ExprJoinedStr) -> Result<HirExpr> {
        let mut parts = Vec::new();

        for value in js.values {
            match value {
                ast::Expr::Constant(c) => {
                    if let ast::Constant::Str(s) = c.value {
                        parts.push(FStringPart::Literal(s.to_string()));
                    }
                }
                ast::Expr::FormattedValue(fv) => {
                    let expr = Self::convert_formatted_value(fv)?;
                    parts.push(FStringPart::Expr(Box::new(expr)));
                }
                _ => {
                    let expr = Self::convert(value)?;
                    parts.push(FStringPart::Expr(Box::new(expr)));
                }
            }
        }

        Ok(HirExpr::FString { parts })
    }

    fn convert_formatted_value(fv: ast::ExprFormattedValue) -> Result<HirExpr> {
        let expr = Self::convert(*fv.value)?;
        let Some(spec_expr) = fv.format_spec else {
            return Ok(expr);
        };
        let mut spec = Self::extract_fstring_format_spec(*spec_expr)?;
        if !spec.is_empty() && fv.conversion != ast::ConversionFlag::None {
            spec = fstring_format::CONVERSION_SPEC_MARKER.to_string();
        }
        if spec.is_empty() {
            Ok(expr)
        } else {
            Ok(fstring_format::wrap_fstring_format_spec(expr, spec))
        }
    }

    fn extract_fstring_format_spec(spec_expr: ast::Expr) -> Result<String> {
        match spec_expr {
            ast::Expr::Constant(c) => match c.value {
                ast::Constant::Str(s) => Ok(s.to_string()),
                _ => Ok(fstring_format::DYNAMIC_SPEC_MARKER.to_string()),
            },
            ast::Expr::JoinedStr(js) => {
                let mut spec = String::new();
                for part in js.values {
                    match part {
                        ast::Expr::Constant(c) => {
                            if let ast::Constant::Str(s) = c.value {
                                spec.push_str(&s);
                            }
                        }
                        _ => return Ok(fstring_format::DYNAMIC_SPEC_MARKER.to_string()),
                    }
                }
                Ok(spec)
            }
            _ => Ok(fstring_format::DYNAMIC_SPEC_MARKER.to_string()),
        }
    }

    fn convert_ifexp(i: ast::ExprIfExp) -> Result<HirExpr> {
        let test = Box::new(Self::convert(*i.test)?);
        let body = Box::new(Self::convert(*i.body)?);
        let orelse = Box::new(Self::convert(*i.orelse)?);
        Ok(HirExpr::IfExpr { test, body, orelse })
    }

    /// Convert walrus operator (named expression)
    /// Python: (n := len(text)) assigns len(text) to n and evaluates to len(text)
    /// DEPYLER-0188: Support assignment expressions in various contexts
    fn convert_named_expr(ne: ast::ExprNamedExpr) -> Result<HirExpr> {
        // Extract the target variable name
        let target = if let ast::Expr::Name(n) = *ne.target {
            n.id.to_string()
        } else {
            bail!("Walrus operator target must be a simple variable name");
        };

        // Convert the value expression
        let value = Box::new(Self::convert(*ne.value)?);

        Ok(HirExpr::NamedExpr { target, value })
    }
}

// ============================================================================
// DEPYLER-0427: Helper functions for nested function support
// ============================================================================

/// Convert parameters for nested functions
fn convert_nested_function_params(args: &ast::Arguments) -> Result<Vec<HirParam>> {
    let mut params = Vec::new();

    // Calculate number of args without defaults
    let num_args = args.args.len();
    let defaults_vec: Vec<_> = args.defaults().collect();
    let num_defaults = defaults_vec.len();
    let first_default_idx = num_args.saturating_sub(num_defaults);

    for (i, arg) in args.args.iter().enumerate() {
        let name = arg.def.arg.to_string();
        let ty = if let Some(annotation) = &arg.def.annotation {
            super::type_extraction::TypeExtractor::extract_type(annotation)?
        } else {
            Type::Unknown
        };

        // Check if this parameter has a default value
        let default = if i >= first_default_idx {
            let default_idx = i - first_default_idx;
            if let Some(default_expr) = defaults_vec.get(default_idx) {
                Some(ExprConverter::convert((*default_expr).clone())?)
            } else {
                None
            }
        } else {
            None
        };

        params.push(HirParam { name, ty, default, is_vararg: false });
    }

    // DEPYLER-0507: Handle variadic parameter (*args)
    if let Some(vararg) = &args.vararg {
        let name = vararg.arg.to_string();
        let ty = if let Some(annotation) = &vararg.annotation {
            super::type_extraction::TypeExtractor::extract_type(annotation)?
        } else {
            Type::Unknown
        };

        params.push(HirParam { name, ty, default: None, is_vararg: true });
    }

    Ok(params)
}

/// Extract docstring and convert body for nested functions
fn extract_nested_function_body(body: Vec<ast::Stmt>) -> Result<(Option<String>, Vec<HirStmt>)> {
    if body.is_empty() {
        return Ok((None, vec![]));
    }

    // Check if first statement is a docstring
    let (docstring, remaining_body) = if let ast::Stmt::Expr(expr_stmt) = &body[0] {
        if let ast::Expr::Constant(c) = &*expr_stmt.value {
            if let ast::Constant::Str(s) = &c.value {
                (Some(s.to_string()), &body[1..])
            } else {
                (None, &body[..])
            }
        } else {
            (None, &body[..])
        }
    } else {
        (None, &body[..])
    };

    // Convert remaining statements
    let hir_body = convert_body(remaining_body.to_vec())?;

    Ok((docstring, hir_body))
}
