//! Lambda, generator, formatting, and conditional expression conversion
//!
//! Contains convert_lambda, convert_await, convert_yield, convert_fstring,
//! convert_ifexpr, apply_truthiness_conversion, convert_sort_by_key,
//! convert_generator_expression, convert_nested_generators, build_nested_chain,
//! parse_target_pattern, convert_named_expr.

#[cfg(feature = "decision-tracing")]
use crate::decision_trace::DecisionCategory;
use crate::hir::*;
use crate::rust_gen::context::{CodeGenContext, ToRustExpr};
use crate::rust_gen::expr_gen::ExpressionConverter;
use crate::rust_gen::keywords;
use crate::rust_gen::truthiness_helpers::{
    is_collection_generic_base, is_collection_type_name, is_collection_var_name,
    is_option_var_name, is_string_var_name,
};
use crate::trace_decision;
use anyhow::{bail, Result};
use syn::{self, parse_quote};

impl<'a, 'b> ExpressionConverter<'a, 'b> {
    pub(crate) fn convert_lambda(
        &mut self,
        params: &[String],
        body: &HirExpr,
    ) -> Result<syn::Expr> {
        // CITL: Trace lambda/closure conversion decision
        trace_decision!(
            category = DecisionCategory::Ownership,
            name = "lambda_closure",
            chosen = "closure",
            alternatives = ["fn_pointer", "closure_move", "closure_ref", "boxed_fn"],
            confidence = 0.87
        );

        // DEPYLER-1202: Variable Capture Pass - Identify captured variables from outer scope
        // Python lambdas freely capture outer scope variables. Rust move closures need
        // to have non-Copy types cloned before capture to avoid use-after-move errors.
        let param_set: std::collections::HashSet<String> = params.iter().cloned().collect();
        let body_vars = crate::rust_gen::var_analysis::collect_vars_in_expr(body);
        let captured_vars: Vec<String> =
            body_vars.into_iter().filter(|v| !param_set.contains(v)).collect();

        // DEPYLER-1202: Generate clone statements for non-Copy captured variables
        let mut clone_stmts: Vec<proc_macro2::TokenStream> = Vec::new();
        let mut clone_mappings: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        for var_name in &captured_vars {
            // Skip 'self' - it's handled differently
            if var_name == "self" {
                continue;
            }

            // DEPYLER-1202 FIX: Only capture variables that EXIST in the outer scope
            // Variables not in ctx.var_types are likely:
            // - Loop variables from comprehensions (x in [x*2 for x in lst])
            // - Builtins (True, False, None)
            // - Function/class names
            // These don't need to be captured since they're not outer scope variables
            let var_type = match self.ctx.var_types.get(var_name) {
                Some(ty) => ty.clone(),
                None => continue, // Not in outer scope - skip
            };

            // Only clone non-Copy types
            if !var_type.is_copy() {
                let safe_var = crate::rust_gen::keywords::safe_ident(var_name);
                let clone_var_name = format!("{}_capture", var_name);
                let clone_var = crate::rust_gen::keywords::safe_ident(&clone_var_name);

                // Generate: let prefix_capture = prefix.clone();
                clone_stmts.push(quote::quote! {
                    let #clone_var = #safe_var.clone();
                });

                clone_mappings.insert(var_name.clone(), clone_var_name);
            }
        }

        // DEPYLER-0597: Use safe_ident to escape Rust keywords in lambda parameters
        // DEPYLER-1117: Add type annotations to fix E0282 errors
        // Parameters are typed based on body expression analysis
        let param_tokens: Vec<proc_macro2::TokenStream> = params
            .iter()
            .map(|p| {
                let ident = crate::rust_gen::keywords::safe_ident(p);
                // DEPYLER-1117: Infer type from body usage
                if let Some(ty) = self.infer_lambda_param_type(p, body) {
                    quote::quote! { #ident: #ty }
                } else {
                    quote::quote! { #ident }
                }
            })
            .collect();

        // DEPYLER-1202: Convert body expression with captured variable substitution
        // For captured variables that we cloned, we need to reference the clone
        let body_expr = if clone_mappings.is_empty() {
            body.to_rust_expr(self.ctx)?
        } else {
            // Substitute captured variables with their cloned versions in the body
            let substituted_body = self.substitute_captured_vars(body, &clone_mappings);
            substituted_body.to_rust_expr(self.ctx)?
        };

        // Generate closure
        // DEPYLER-0837: Use `move` closures to match Python's closure semantics
        // Python closures capture variables by reference but extend their lifetime
        // Rust requires `move` when returning closures that capture local variables
        let closure: syn::Expr = if params.is_empty() {
            // No parameters
            parse_quote! { move || #body_expr }
        } else if params.len() == 1 {
            // Single parameter with type annotation
            let param = &param_tokens[0];
            parse_quote! { move |#param| #body_expr }
        } else {
            // Multiple parameters with type annotations
            parse_quote! { move |#(#param_tokens),*| #body_expr }
        };

        // DEPYLER-1202: Wrap closure in a block with clone statements if needed
        if clone_stmts.is_empty() {
            Ok(closure)
        } else {
            Ok(parse_quote! {
                {
                    #(#clone_stmts)*
                    #closure
                }
            })
        }
    }

    /// DEPYLER-1202: Substitute captured variable references with their cloned versions
    /// This creates a modified copy of the body expression with renamed variables
    fn substitute_captured_vars(
        &self,
        expr: &HirExpr,
        mappings: &std::collections::HashMap<String, String>,
    ) -> HirExpr {
        match expr {
            HirExpr::Var(name) => {
                if let Some(new_name) = mappings.get(name) {
                    HirExpr::Var(new_name.clone())
                } else {
                    expr.clone()
                }
            }
            HirExpr::Binary { left, op, right } => HirExpr::Binary {
                left: Box::new(self.substitute_captured_vars(left, mappings)),
                op: *op,
                right: Box::new(self.substitute_captured_vars(right, mappings)),
            },
            HirExpr::Unary { op, operand } => HirExpr::Unary {
                op: *op,
                operand: Box::new(self.substitute_captured_vars(operand, mappings)),
            },
            HirExpr::Call { func, args, kwargs } => HirExpr::Call {
                func: func.clone(),
                args: args.iter().map(|a| self.substitute_captured_vars(a, mappings)).collect(),
                kwargs: kwargs
                    .iter()
                    .map(|(k, v)| (k.clone(), self.substitute_captured_vars(v, mappings)))
                    .collect(),
            },
            HirExpr::MethodCall { object, method, args, kwargs } => HirExpr::MethodCall {
                object: Box::new(self.substitute_captured_vars(object, mappings)),
                method: method.clone(),
                args: args.iter().map(|a| self.substitute_captured_vars(a, mappings)).collect(),
                kwargs: kwargs
                    .iter()
                    .map(|(k, v)| (k.clone(), self.substitute_captured_vars(v, mappings)))
                    .collect(),
            },
            HirExpr::Index { base, index } => HirExpr::Index {
                base: Box::new(self.substitute_captured_vars(base, mappings)),
                index: Box::new(self.substitute_captured_vars(index, mappings)),
            },
            HirExpr::Attribute { value, attr } => HirExpr::Attribute {
                value: Box::new(self.substitute_captured_vars(value, mappings)),
                attr: attr.clone(),
            },
            HirExpr::IfExpr { test, body, orelse } => HirExpr::IfExpr {
                test: Box::new(self.substitute_captured_vars(test, mappings)),
                body: Box::new(self.substitute_captured_vars(body, mappings)),
                orelse: Box::new(self.substitute_captured_vars(orelse, mappings)),
            },
            HirExpr::List(elements) => HirExpr::List(
                elements.iter().map(|e| self.substitute_captured_vars(e, mappings)).collect(),
            ),
            HirExpr::Tuple(elements) => HirExpr::Tuple(
                elements.iter().map(|e| self.substitute_captured_vars(e, mappings)).collect(),
            ),
            HirExpr::Set(elements) => HirExpr::Set(
                elements.iter().map(|e| self.substitute_captured_vars(e, mappings)).collect(),
            ),
            HirExpr::Dict(pairs) => HirExpr::Dict(
                pairs
                    .iter()
                    .map(|(k, v)| {
                        (
                            self.substitute_captured_vars(k, mappings),
                            self.substitute_captured_vars(v, mappings),
                        )
                    })
                    .collect(),
            ),
            // Lambda within lambda - recursively substitute, but inner lambda params shadow
            HirExpr::Lambda { params, body } => {
                // Create new mappings excluding shadowed params
                let mut inner_mappings = mappings.clone();
                for p in params {
                    inner_mappings.remove(p);
                }
                HirExpr::Lambda {
                    params: params.clone(),
                    body: Box::new(self.substitute_captured_vars(body, &inner_mappings)),
                }
            }
            // Other expression types - clone as-is (they don't contain variable references
            // or are handled through other means)
            _ => expr.clone(),
        }
    }

    pub(crate) fn convert_await(&mut self, value: &HirExpr) -> Result<syn::Expr> {
        let value_expr = value.to_rust_expr(self.ctx)?;
        // DEPYLER-1024: In NASA mode, strip .await since async is converted to sync
        if self.ctx.type_mapper.nasa_mode {
            Ok(value_expr)
        } else {
            Ok(parse_quote! { #value_expr.await })
        }
    }

    pub(crate) fn convert_yield(&mut self, value: &Option<Box<HirExpr>>) -> Result<syn::Expr> {
        if self.ctx.in_generator {
            // Inside Iterator::next() - convert to return Some(value)
            if let Some(v) = value {
                let value_expr = v.to_rust_expr(self.ctx)?;
                Ok(parse_quote! { return Some(#value_expr) })
            } else {
                Ok(parse_quote! { return None })
            }
        } else {
            // Outside generator context - keep as yield (placeholder for future)
            if let Some(v) = value {
                let value_expr = v.to_rust_expr(self.ctx)?;
                Ok(parse_quote! { yield #value_expr })
            } else {
                Ok(parse_quote! { yield })
            }
        }
    }

    pub(crate) fn convert_fstring(&mut self, parts: &[FStringPart]) -> Result<syn::Expr> {
        if parts.is_empty() {
            return Ok(parse_quote! { "".to_string() });
        }
        if !parts.iter().any(|p| matches!(p, FStringPart::Expr(_))) {
            let result: String = parts
                .iter()
                .filter_map(|p| match p {
                    FStringPart::Literal(s) => Some(s.as_str()),
                    FStringPart::Expr(_) => None,
                })
                .collect();
            return Ok(parse_quote! { #result.to_string() });
        }

        let mut template = String::new();
        let mut args = Vec::new();
        for part in parts {
            self.append_fstring_part(part, &mut template, &mut args)?;
        }
        if args.is_empty() {
            Ok(parse_quote! { #template.to_string() })
        } else {
            Ok(parse_quote! { format!(#template, #(#args),*) })
        }
    }

    fn append_fstring_part(
        &mut self,
        part: &FStringPart,
        template: &mut String,
        args: &mut Vec<syn::Expr>,
    ) -> Result<()> {
        match part {
            FStringPart::Literal(s) => {
                for ch in s.chars() {
                    match ch {
                        '{' => template.push_str("{{"),
                        '}' => template.push_str("}}"),
                        _ => template.push(ch),
                    }
                }
            }
            FStringPart::Expr(expr) => {
                let (placeholder, final_arg) = self.convert_fstring_expr_part(expr)?;
                template.push_str(&placeholder);
                args.push(final_arg);
            }
        }
        Ok(())
    }

    fn convert_fstring_expr_part(&mut self, expr: &HirExpr) -> Result<(String, syn::Expr)> {
        let (inner_expr, format_spec) =
            crate::hir::fstring_format::unwrap_fstring_format_spec(expr);
        let arg_expr = inner_expr.to_rust_expr(self.ctx)?;

        if let Some(spec) = format_spec {
            return self.convert_fstring_spec_part(inner_expr, spec, arg_expr);
        }

        let is_argparse_option = self.fstring_is_argparse_option(inner_expr);
        let is_pathbuf = self.fstring_is_pathbuf(inner_expr);
        let final_arg = if is_argparse_option {
            parse_quote! {
                {
                    match &#arg_expr {
                        Some(v) => format!("{}", v),
                        None => "None".to_string(),
                    }
                }
            }
        } else if is_pathbuf {
            parse_quote! { #arg_expr.display() }
        } else {
            arg_expr
        };

        let placeholder = if is_argparse_option || is_pathbuf {
            "{}".to_string()
        } else if self.fstring_needs_debug_fmt(inner_expr) {
            "{:?}".to_string()
        } else {
            "{}".to_string()
        };
        Ok((placeholder, final_arg))
    }

    fn convert_fstring_spec_part(
        &self,
        expr: &HirExpr,
        spec: &str,
        mut arg: syn::Expr,
    ) -> Result<(String, syn::Expr)> {
        if self.fstring_spec_on_path(expr) {
            anyhow::bail!(
                "Unsupported f-string format spec '{spec}' on a Path: Python raises TypeError here; format str(path) instead"
            );
        }
        let (is_option, is_int) = self.fstring_spec_value_kind(expr);
        if is_option {
            // Python raises TypeError when a spec is applied to None
            arg = parse_quote! {
                (#arg).as_ref().expect("unsupported format string passed to NoneType.__format__")
            };
        }
        // Rust ignores precision on integers, so `f` must see a float
        if is_int && spec.ends_with(['f', 'F']) {
            arg = parse_quote! { ((#arg).clone() as f64) };
        }
        crate::rust_gen::fstring_spec::apply_format_spec(spec, arg)
    }

    /// `(value is an Option, value or its payload is an int)`
    fn fstring_spec_value_kind(&self, expr: &HirExpr) -> (bool, bool) {
        if self.fstring_is_argparse_option(expr) {
            return (true, false);
        }
        match expr {
            HirExpr::Var(name) => match self.ctx.var_types.get(name) {
                Some(Type::Optional(inner)) => (true, **inner == Type::Int),
                other => (false, other == Some(&Type::Int)),
            },
            HirExpr::Call { func, .. } => {
                (self.ctx.option_returning_functions.contains(func), func == "len")
            }
            _ => (false, false),
        }
    }

    fn fstring_spec_on_path(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::MethodCall { object, method, .. } => {
                Self::is_pathbuf_returning_method(method) && self.fstring_is_pathbuf(object)
            }
            _ => self.fstring_is_pathbuf(expr),
        }
    }

    fn fstring_is_argparse_option(&self, expr: &HirExpr) -> bool {
        let (value, attr) = match expr {
            HirExpr::Attribute { value, attr } => (value, attr),
            _ => return false,
        };
        let obj_name = match value.as_ref() {
            HirExpr::Var(name) => name,
            _ => return false,
        };
        if !self.is_argparse_args_var(obj_name) {
            return false;
        }
        self.is_argparse_optional_field(attr)
    }

    fn is_argparse_args_var(&self, obj_name: &str) -> bool {
        self.ctx.argparser_tracker.parsers.values().any(|parser_info| {
            parser_info.args_var.as_ref().is_some_and(|args_var| args_var == obj_name)
        })
    }

    fn is_argparse_optional_field(&self, attr: &str) -> bool {
        self.ctx.argparser_tracker.parsers.values().any(|parser_info| {
            parser_info.arguments.iter().any(|arg| {
                let field_name = arg.rust_field_name();
                if field_name != *attr {
                    return false;
                }
                if matches!(arg.action.as_deref(), Some("store_true") | Some("store_false")) {
                    return false;
                }
                !arg.is_positional && !arg.required.unwrap_or(false) && arg.default.is_none()
            })
        })
    }

    fn fstring_needs_debug_fmt(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Var(var_name) => self.fstring_var_needs_debug(var_name),
            HirExpr::Call { func, .. } => {
                self.ctx.result_returning_functions.contains(func)
                    || self.ctx.option_returning_functions.contains(func)
            }
            HirExpr::MethodCall { method, .. } => Self::is_vec_returning_method(method),
            HirExpr::Attribute { value, attr } => self.fstring_attr_needs_debug(value, attr),
            _ => false,
        }
    }

    fn fstring_var_needs_debug(&self, var_name: &str) -> bool {
        if let Some(var_type) = self.ctx.var_types.get(var_name) {
            matches!(
                var_type,
                Type::List(_)
                    | Type::Dict(_, _)
                    | Type::Set(_)
                    | Type::Tuple(_)
                    | Type::Optional(_)
            )
        } else {
            true
        }
    }

    fn is_vec_returning_method(method: &str) -> bool {
        matches!(
            method,
            "groups"
                | "split"
                | "split_whitespace"
                | "splitlines"
                | "findall"
                | "keys"
                | "values"
                | "items"
        )
    }

    fn fstring_attr_needs_debug(&self, value: &HirExpr, attr: &str) -> bool {
        let obj_name = match value {
            HirExpr::Var(name) => name,
            _ => return false,
        };
        if !self.is_argparse_args_var(obj_name) {
            return false;
        }
        self.is_argparse_collection_field(attr)
    }

    fn is_argparse_collection_field(&self, attr: &str) -> bool {
        self.ctx.argparser_tracker.parsers.values().any(|parser_info| {
            parser_info.arguments.iter().any(|arg| {
                let field_name = arg.rust_field_name();
                if field_name != *attr {
                    return false;
                }
                let is_vec_from_nargs = matches!(arg.nargs.as_deref(), Some("+") | Some("*"));
                let is_collection_type = if let Some(ref arg_type) = arg.arg_type {
                    matches!(arg_type, Type::List(_) | Type::Dict(_, _) | Type::Set(_))
                } else {
                    false
                };
                is_vec_from_nargs || is_collection_type
            })
        })
    }

    fn fstring_is_pathbuf(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Var(var_name) => self.is_pathbuf_var(var_name),
            HirExpr::MethodCall { method, .. } => Self::is_pathbuf_returning_method(method),
            HirExpr::Attribute { value, attr } => self.is_pathbuf_attribute(value, attr),
            _ => false,
        }
    }

    fn is_pathbuf_var(&self, var_name: &str) -> bool {
        self.ctx
            .var_types
            .get(var_name)
            .map(|t| matches!(t, Type::Custom(ref s) if s == "PathBuf" || s == "Path"))
            .unwrap_or(false)
    }

    fn is_pathbuf_returning_method(method: &str) -> bool {
        matches!(method, "parent" | "with_name" | "with_suffix" | "with_stem" | "join")
    }

    fn is_pathbuf_attribute(&self, value: &HirExpr, attr: &str) -> bool {
        if attr != "parent" {
            return false;
        }
        if let HirExpr::Var(var_name) = value {
            self.is_pathbuf_var(var_name)
        } else {
            false
        }
    }

    pub(crate) fn convert_ifexpr(
        &mut self,
        test: &HirExpr,
        body: &HirExpr,
        orelse: &HirExpr,
    ) -> Result<syn::Expr> {
        if test == body {
            return body.to_rust_expr(self.ctx);
        }
        if let HirExpr::Var(var_name) = test {
            if self.is_option_variable(var_name) && self.body_uses_option_var_method(body, var_name)
            {
                return self.generate_option_if_let_expr(var_name, body, orelse);
            }
        }

        let test_expr =
            Self::apply_truthiness_conversion(test, test.to_rust_expr(self.ctx)?, self.ctx);
        let body_expr = body.to_rust_expr(self.ctx)?;
        let orelse_expr = orelse.to_rust_expr(self.ctx)?;
        Ok(self.unify_ifexpr_branches(test_expr, body, body_expr, orelse, orelse_expr))
    }

    fn unify_ifexpr_branches(
        &self,
        test_expr: syn::Expr,
        body: &HirExpr,
        body_expr: syn::Expr,
        orelse: &HirExpr,
        orelse_expr: syn::Expr,
    ) -> syn::Expr {
        let file_stdout_mix = (self.is_file_creating_expr(body) && self.is_stdout_expr(orelse))
            || (self.is_stdout_expr(body) && self.is_file_creating_expr(orelse));
        if file_stdout_mix {
            return parse_quote! {
                if #test_expr { Box::new(#body_expr) as Box<dyn std::io::Write> } else { Box::new(#orelse_expr) }
            };
        }

        if let Some(coerced) = self.try_coerce_float_ifexpr_orelse(body, orelse) {
            return parse_quote! { if #test_expr { #body_expr } else { #coerced } };
        }

        let body_is_dv = self.expr_returns_depyler_value(body);
        let orelse_is_dv = self.expr_returns_depyler_value(orelse);
        if body_is_dv && !orelse_is_dv {
            let lifted = self.lift_to_depyler_value(orelse, orelse_expr);
            return parse_quote! { if #test_expr { #body_expr } else { #lifted } };
        }
        if !body_is_dv && orelse_is_dv {
            let lifted = self.lift_to_depyler_value(body, body_expr);
            return parse_quote! { if #test_expr { #lifted } else { #orelse_expr } };
        }

        parse_quote! { if #test_expr { #body_expr } else { #orelse_expr } }
    }

    fn try_coerce_float_ifexpr_orelse(
        &self,
        body: &HirExpr,
        orelse: &HirExpr,
    ) -> Option<syn::Expr> {
        let HirExpr::Literal(Literal::Int(n)) = orelse else {
            return None;
        };
        if !self.expr_returns_float(body) {
            return None;
        }
        if self.expr_returns_f32(body) {
            let val = *n as f32;
            Some(parse_quote! { #val })
        } else {
            let val = *n as f64;
            Some(parse_quote! { #val })
        }
    }
    /// DEPYLER-1071: Generate `if let Some(ref val) = option_var { body } else { orelse }`
    /// with the option variable replaced by the unwrapped val in the body
    fn generate_option_if_let_expr(
        &mut self,
        var_name: &str,
        body: &HirExpr,
        orelse: &HirExpr,
    ) -> Result<syn::Expr> {
        let var_ident = keywords::safe_ident(var_name);
        let val_name = format!("{}_val", var_name);
        let val_ident = keywords::safe_ident(&val_name);

        // Create a temporary context with the unwrapped variable name
        // We'll transform the body to use the unwrapped value
        let body_with_substitution = self.substitute_var_in_expr(body, var_name, &val_name);
        let body_expr = body_with_substitution.to_rust_expr(self.ctx)?;
        let orelse_expr = orelse.to_rust_expr(self.ctx)?;

        // Check if orelse is None - if so, use Option::map pattern
        if matches!(orelse, HirExpr::Literal(Literal::None)) {
            // Pattern: `x.method() if x else None` → `x.map(|x_val| x_val.method())`
            Ok(parse_quote! {
                #var_ident.as_ref().map(|#val_ident| #body_expr)
            })
        } else {
            // Pattern: `x.method() if x else default` → `if let Some(ref x_val) = x { body } else { orelse }`
            Ok(parse_quote! {
                if let Some(ref #val_ident) = #var_ident { #body_expr } else { #orelse_expr }
            })
        }
    }

    /// DEPYLER-1071: Recursively substitute a variable name in an expression
    fn substitute_var_in_expr(&self, expr: &HirExpr, old_name: &str, new_name: &str) -> HirExpr {
        match expr {
            HirExpr::Var(name) if name == old_name => HirExpr::Var(new_name.to_string()),
            HirExpr::MethodCall { object, method, args, kwargs } => HirExpr::MethodCall {
                object: Box::new(self.substitute_var_in_expr(object, old_name, new_name)),
                method: method.clone(),
                args: args
                    .iter()
                    .map(|a| self.substitute_var_in_expr(a, old_name, new_name))
                    .collect(),
                kwargs: kwargs
                    .iter()
                    .map(|(k, v)| (k.clone(), self.substitute_var_in_expr(v, old_name, new_name)))
                    .collect(),
            },
            HirExpr::Attribute { value, attr } => HirExpr::Attribute {
                value: Box::new(self.substitute_var_in_expr(value, old_name, new_name)),
                attr: attr.clone(),
            },
            HirExpr::Call { func, args, kwargs } => HirExpr::Call {
                func: func.clone(),
                args: args
                    .iter()
                    .map(|a| self.substitute_var_in_expr(a, old_name, new_name))
                    .collect(),
                kwargs: kwargs
                    .iter()
                    .map(|(k, v)| (k.clone(), self.substitute_var_in_expr(v, old_name, new_name)))
                    .collect(),
            },
            // For other expression types, return as-is (could be extended if needed)
            _ => expr.clone(),
        }
    }

    /// Apply Python truthiness conversion to non-boolean conditions
    /// Python: `if val:` where val is String/List/Dict/Set/Optional/Int/Float
    /// Rust: `if !val.is_empty()` / `if val.is_some()` / `if val != 0`
    pub(crate) fn apply_truthiness_conversion(
        condition: &HirExpr,
        cond_expr: syn::Expr,
        ctx: &CodeGenContext,
    ) -> syn::Expr {
        let HirExpr::Var(var_name) = condition else {
            return cond_expr;
        };
        if let Some(var_type) = ctx.var_types.get(var_name) {
            if let Some(converted) = Self::truthiness_for_type(var_type, &cond_expr) {
                return converted;
            }
        }
        Self::truthiness_for_var_name(var_name, cond_expr)
    }

    fn truthiness_for_type(var_type: &Type, cond_expr: &syn::Expr) -> Option<syn::Expr> {
        match var_type {
            Type::Bool => Some(cond_expr.clone()),
            Type::String | Type::List(_) | Type::Dict(_, _) | Type::Set(_) => {
                Some(parse_quote! { !#cond_expr.is_empty() })
            }
            Type::Optional(_) => Some(parse_quote! { #cond_expr.is_some() }),
            Type::Int => Some(parse_quote! { #cond_expr != 0 }),
            Type::Float => Some(parse_quote! { #cond_expr != 0.0 }),
            Type::Custom(type_name) if is_collection_type_name(type_name) => {
                Some(parse_quote! { !#cond_expr.is_empty() })
            }
            Type::Generic { base, .. } if is_collection_generic_base(base) => {
                Some(parse_quote! { !#cond_expr.is_empty() })
            }
            _ => None,
        }
    }

    fn truthiness_for_var_name(var_name: &str, cond_expr: syn::Expr) -> syn::Expr {
        if is_string_var_name(var_name) || is_collection_var_name(var_name) {
            parse_quote! { !#cond_expr.is_empty() }
        } else if is_option_var_name(var_name) {
            parse_quote! { #cond_expr.is_some() }
        } else {
            cond_expr
        }
    }

    pub(crate) fn convert_sort_by_key(
        &mut self,
        iterable: &HirExpr,
        key_params: &[String],
        key_body: &HirExpr,
        reverse_expr: &Option<Box<HirExpr>>,
    ) -> Result<syn::Expr> {
        let iter_expr = iterable.to_rust_expr(self.ctx)?;

        // DEPYLER-0502: Convert reverse_expr to Rust expression (supports variables and expressions)
        // If None, default to false (no reversal)
        let reverse_rust_expr = if let Some(expr) = reverse_expr {
            expr.to_rust_expr(self.ctx)?
        } else {
            parse_quote! { false }
        };

        // DEPYLER-0307: Check if this is an identity function (lambda x: x)
        // If so, use simple .sort() instead of .sort_by_key()
        let is_identity =
            key_params.len() == 1 && matches!(key_body, HirExpr::Var(v) if v == &key_params[0]);

        if is_identity {
            // Identity function: just sort() + conditional reverse()
            return Ok(parse_quote! {
                {
                    let mut __sorted_result = #iter_expr.clone();
                    __sorted_result.sort();
                    if #reverse_rust_expr {
                        __sorted_result.reverse();
                    }
                    __sorted_result
                }
            });
        }

        // Non-identity key function: use sort_by_key
        let body_expr = key_body.to_rust_expr(self.ctx)?;

        // DEPYLER-0597: Use safe_ident to escape Rust keywords in sorted key lambda parameters
        let param_pat: syn::Pat = if key_params.len() == 1 {
            let param = crate::rust_gen::keywords::safe_ident(&key_params[0]);
            parse_quote! { #param }
        } else {
            bail!("sorted() key lambda must have exactly one parameter");
        };

        // DEPYLER-0502: Generate code with runtime conditional reverse
        // { let mut result = iterable.clone(); result.sort_by_key(|param| body); if reverse_expr { result.reverse(); } result }
        Ok(parse_quote! {
            {
                let mut __sorted_result = #iter_expr.clone();
                __sorted_result.sort_by_key(|#param_pat| #body_expr);
                if #reverse_rust_expr {
                    __sorted_result.reverse();
                }
                __sorted_result
            }
        })
    }

    pub(crate) fn convert_generator_expression(
        &mut self,
        element: &HirExpr,
        generators: &[crate::hir::HirComprehension],
    ) -> Result<syn::Expr> {
        if generators.is_empty() {
            bail!("Generator expression must have at least one generator");
        }
        if generators.len() == 1 {
            return self.convert_single_generator(element, &generators[0]);
        }
        self.convert_nested_generators(element, generators)
    }

    fn convert_single_generator(
        &mut self,
        element: &HirExpr,
        gen: &crate::hir::HirComprehension,
    ) -> Result<syn::Expr> {
        let iter_expr = gen.iter.to_rust_expr(self.ctx)?;
        let target_pat = self.parse_target_pattern(&gen.target)?;
        if self.is_string_var_expr(&gen.iter) {
            self.ctx.char_iter_vars.insert(gen.target.clone());
        }
        let element_expr = element.to_rust_expr(self.ctx)?;

        let mut chain = self.build_generator_iter_chain(gen, iter_expr);
        chain = Self::apply_zip_tuple_clone(gen, chain);
        chain = self.apply_generator_filters(gen, &target_pat, chain)?;

        if self.ctx.returns_impl_iterator {
            Ok(parse_quote! { #chain.map(move |#target_pat| #element_expr) })
        } else {
            Ok(parse_quote! { #chain.map(|#target_pat| #element_expr) })
        }
    }

    fn is_string_var_expr(&self, expr: &HirExpr) -> bool {
        matches!(
            expr,
            HirExpr::Var(var_name)
                if matches!(self.ctx.var_types.get(var_name), Some(crate::hir::Type::String))
        )
    }

    fn is_csv_reader_var_expr(expr: &HirExpr) -> bool {
        let HirExpr::Var(var_name) = expr else {
            return false;
        };
        var_name == "reader"
            || var_name.contains("csv")
            || var_name.ends_with("_reader")
            || var_name.starts_with("reader_")
    }

    fn is_file_iter_var_expr(expr: &HirExpr) -> bool {
        let HirExpr::Var(var_name) = expr else {
            return false;
        };
        matches!(var_name.as_str(), "f" | "file" | "input" | "output")
            || var_name.ends_with("_file")
            || var_name.starts_with("file_")
    }

    fn build_generator_iter_chain(
        &mut self,
        gen: &crate::hir::HirComprehension,
        iter_expr: syn::Expr,
    ) -> syn::Expr {
        if Self::is_csv_reader_var_expr(&gen.iter) {
            self.ctx.needs_csv = true;
            return parse_quote! {
                #iter_expr.deserialize::<std::collections::HashMap<String, String>>().filter_map(|result| result.ok())
            };
        }
        if Self::is_file_iter_var_expr(&gen.iter) {
            self.ctx.needs_bufread = true;
            return parse_quote! {
                std::io::BufReader::new(#iter_expr).lines().map(|l| l.unwrap_or_default())
            };
        }
        let iter_expr = if matches!(&*gen.iter, HirExpr::Var(_)) {
            iter_expr
        } else {
            self.wrap_range_in_parens(iter_expr)
        };
        if self.is_numpy_array_expr(&gen.iter) {
            return parse_quote! { #iter_expr.as_slice().iter().cloned() };
        }
        if self.is_json_value_iteration(&gen.iter) {
            return parse_quote! { #iter_expr.as_array().unwrap_or(&vec![]).iter().cloned() };
        }
        if matches!(&*gen.iter, HirExpr::Var(_)) {
            if self.is_string_var_expr(&gen.iter) {
                self.ctx.char_iter_vars.insert(gen.target.clone());
                return parse_quote! { #iter_expr.chars() };
            }
            return parse_quote! { #iter_expr.iter().cloned() };
        }
        parse_quote! { #iter_expr.into_iter() }
    }

    fn apply_zip_tuple_clone(gen: &crate::hir::HirComprehension, chain: syn::Expr) -> syn::Expr {
        let is_zip = matches!(&*gen.iter, HirExpr::Call { func, .. } if func == "zip");
        if !is_zip || !gen.target.contains(',') {
            return chain;
        }
        let clean = gen.target.trim_start_matches('(').trim_end_matches(')');
        let vars: Vec<&str> = clean.split(',').map(str::trim).collect();
        if vars.len() == 2 && !vars[0].is_empty() && !vars[1].is_empty() {
            let a = syn::Ident::new(vars[0], proc_macro2::Span::call_site());
            let b = syn::Ident::new(vars[1], proc_macro2::Span::call_site());
            return parse_quote! { #chain.map(|(#a, #b)| (#a.clone(), #b.clone())) };
        }
        chain
    }

    fn apply_generator_filters(
        &mut self,
        gen: &crate::hir::HirComprehension,
        target_pat: &syn::Pat,
        mut chain: syn::Expr,
    ) -> Result<syn::Expr> {
        let element_type = match &*gen.iter {
            HirExpr::Var(iter_var) => self.ctx.var_types.get(iter_var).and_then(|ty| match ty {
                crate::hir::Type::List(elem) | crate::hir::Type::Set(elem) => {
                    Some(elem.as_ref().clone())
                }
                _ => None,
            }),
            _ => None,
        };
        if let Some(ref elem_ty) = element_type {
            self.ctx.var_types.insert(gen.target.clone(), elem_ty.clone());
        }

        let needs_move = self.ctx.returns_impl_iterator;
        let is_tuple = gen.target.contains(',');
        for cond in &gen.conditions {
            let cond_expr = cond.to_rust_expr(self.ctx)?;
            chain = match (is_tuple, needs_move) {
                (true, true) => parse_quote! { #chain.filter(move |#target_pat| #cond_expr) },
                (true, false) => parse_quote! { #chain.filter(|#target_pat| #cond_expr) },
                (false, true) => parse_quote! { #chain.filter(move |&#target_pat| #cond_expr) },
                (false, false) => parse_quote! { #chain.filter(|&#target_pat| #cond_expr) },
            };
        }

        if element_type.is_some() {
            self.ctx.var_types.remove(&gen.target);
        }
        Ok(chain)
    }

    pub(crate) fn convert_nested_generators(
        &mut self,
        element: &HirExpr,
        generators: &[crate::hir::HirComprehension],
    ) -> Result<syn::Expr> {
        // Start with the outermost generator
        let first_gen = &generators[0];
        let first_iter = first_gen.iter.to_rust_expr(self.ctx)?;
        let first_pat = self.parse_target_pattern(&first_gen.target)?;

        // Build the nested expression recursively
        let inner_expr = self.build_nested_chain(element, generators, 1)?;

        // Start the chain with the first generator
        // DEPYLER-0511: Wrap ranges in parens before .into_iter()
        let first_iter = self.wrap_range_in_parens(first_iter);
        let mut chain: syn::Expr = parse_quote! { #first_iter.into_iter() };

        // DEPYLER-1076: When function returns impl Iterator, closures need `move`
        let needs_move = self.ctx.returns_impl_iterator;

        // DEPYLER-0691: Add filters for first generator's conditions
        // DEPYLER-0820: Use |pattern| not |&pattern| to avoid E0507 on non-Copy types
        for cond in &first_gen.conditions {
            let cond_expr = cond.to_rust_expr(self.ctx)?;
            if needs_move {
                chain = parse_quote! { #chain.filter(move |#first_pat| #cond_expr) };
            } else {
                chain = parse_quote! { #chain.filter(|#first_pat| #cond_expr) };
            }
        }

        // Use flat_map for the first generator
        // DEPYLER-1076: Use move when returning impl Iterator
        if needs_move {
            chain = parse_quote! { #chain.flat_map(move |#first_pat| #inner_expr) };
        } else {
            chain = parse_quote! { #chain.flat_map(|#first_pat| #inner_expr) };
        }

        Ok(chain)
    }

    pub(crate) fn build_nested_chain(
        &mut self,
        element: &HirExpr,
        generators: &[crate::hir::HirComprehension],
        depth: usize,
    ) -> Result<syn::Expr> {
        if depth >= generators.len() {
            // Base case: no more generators, return the element expression
            let element_expr = element.to_rust_expr(self.ctx)?;
            return Ok(element_expr);
        }

        let gen = &generators[depth];
        let iter_expr = gen.iter.to_rust_expr(self.ctx)?;
        let target_pat = self.parse_target_pattern(&gen.target)?;

        // Build the inner expression (recursive)
        let inner_expr = self.build_nested_chain(element, generators, depth + 1)?;

        // DEPYLER-0511: Wrap ranges in parens before .into_iter()
        let iter_expr = self.wrap_range_in_parens(iter_expr);

        // Build the chain for this level
        let mut chain: syn::Expr = parse_quote! { #iter_expr.into_iter() };

        // DEPYLER-0691: Add filters for this generator's conditions
        // DEPYLER-0820: Use |pattern| not |&pattern| to avoid E0507 on non-Copy types
        // DEPYLER-1076: Use move when returning impl Iterator (for captured locals)
        for cond in &gen.conditions {
            let cond_expr = cond.to_rust_expr(self.ctx)?;
            if self.ctx.returns_impl_iterator {
                chain = parse_quote! { #chain.filter(move |#target_pat| #cond_expr) };
            } else {
                chain = parse_quote! { #chain.filter(|#target_pat| #cond_expr) };
            }
        }

        // Use flat_map for intermediate generators, map for the last
        // Note: These already use `move` for capturing outer loop variables
        if depth < generators.len() - 1 {
            // Intermediate generator: use flat_map
            chain = parse_quote! { #chain.flat_map(move |#target_pat| #inner_expr) };
        } else {
            // Last generator: use map
            // DEPYLER-1082: Check if element is just the target variable (identity pattern)
            // In this case, use .copied() instead of .map(|x| x) to dereference
            // This handles (x for lst in lists for x in lst) where lst is &Vec<i32>
            let is_identity = matches!(element, HirExpr::Var(v) if v == &gen.target);
            if is_identity {
                // DEPYLER-1082: Use .copied() for primitive types to dereference
                // This converts Iterator<Item=&T> to Iterator<Item=T> for Copy types
                chain = parse_quote! { #chain.copied() };
            } else {
                chain = parse_quote! { #chain.map(move |#target_pat| #inner_expr) };
            }
        }

        Ok(chain)
    }

    pub(crate) fn parse_target_pattern(&self, target: &str) -> Result<syn::Pat> {
        // Handle simple variable: x
        // Handle tuple: (x, y)
        if target.starts_with('(') && target.ends_with(')') {
            // Tuple pattern
            let inner = &target[1..target.len() - 1];
            let parts: Vec<&str> = inner.split(',').map(|s| s.trim()).collect();
            let idents: Vec<syn::Ident> =
                parts.iter().map(|s| syn::Ident::new(s, proc_macro2::Span::call_site())).collect();
            Ok(parse_quote! { ( #(#idents),* ) })
        } else {
            // Simple variable
            let ident = syn::Ident::new(target, proc_macro2::Span::call_site());
            Ok(parse_quote! { #ident })
        }
    }

    /// DEPYLER-0188: Convert walrus operator (assignment expression)
    /// Python: (x := expr) assigns expr to x and evaluates to expr
    /// Rust: { let x = expr; x } - block expression that assigns and returns
    pub(crate) fn convert_named_expr(
        &mut self,
        target: &str,
        value: &HirExpr,
    ) -> Result<syn::Expr> {
        let ident = syn::Ident::new(target, proc_macro2::Span::call_site());
        let value_expr = value.to_rust_expr(self.ctx)?;

        // Generate: { let target = value; target }
        // This assigns the value and returns it, matching Python's walrus semantics
        Ok(parse_quote! {
            {
                let #ident = #value_expr;
                #ident
            }
        })
    }
}
