//! Parse source syntax; observations and their conditions are manifest data.
use quote::ToTokens;
use serde_json::{json, Value};
use syn::visit::{self, Visit};

#[derive(Default)]
struct Sites {
    function: String,
    conditions: Vec<String>,
    sites: Vec<Value>,
    rejection_callers: Vec<Value>,
}

impl Sites {
    fn attributes(&mut self, attrs: &[syn::Attribute]) {
        self.conditions.extend(
            attrs
                .iter()
                .filter(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
                .map(|a| a.to_token_stream().to_string()),
        );
    }

    fn collect(source: &str) -> syn::Result<Vec<Value>> {
        let file = syn::parse_file(source)?;
        let mut visitor = Self::default();
        visitor.visit_file(&file);
        for site in &mut visitor.sites {
            if site["action"] == "routed-request.CallbackReplyReject" {
                site["callers"] = json!(visitor.rejection_callers);
            }
        }
        Ok(visitor.sites)
    }
}

impl<'ast> Visit<'ast> for Sites {
    fn visit_expr_try(&mut self, expr: &'ast syn::ExprTry) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        visit::visit_expr_try(self, expr);
        self.conditions.truncate(depth);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let depth = self.conditions.len();
        self.attributes(&local.attrs);
        visit::visit_local(self, local);
        self.conditions.truncate(depth);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let depth = self.conditions.len();
        self.attributes(&item.attrs);
        visit::visit_item_impl(self, item);
        self.conditions.truncate(depth);
    }

    fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
        if expr.method == "reject_callback" || expr.method == "trace_result" {
            self.rejection_callers.push(json!({
                "function": self.function,
                "conditions": self.conditions,
                "call": expr.to_token_stream().to_string(),
            }));
        }
        visit::visit_expr_method_call(self, expr);
    }

    fn visit_expr_match(&mut self, expr: &'ast syn::ExprMatch) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        self.conditions
            .push(format!("match {}", expr.expr.to_token_stream()));
        visit::visit_expr_match(self, expr);
        self.conditions.truncate(depth);
    }

    fn visit_expr_while(&mut self, expr: &'ast syn::ExprWhile) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        self.conditions
            .push(format!("while {}", expr.cond.to_token_stream()));
        visit::visit_expr_while(self, expr);
        self.conditions.truncate(depth);
    }

    fn visit_expr_for_loop(&mut self, expr: &'ast syn::ExprForLoop) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        self.conditions.push(format!(
            "for {} in {}",
            expr.pat.to_token_stream(),
            expr.expr.to_token_stream()
        ));
        visit::visit_expr_for_loop(self, expr);
        self.conditions.truncate(depth);
    }

    fn visit_expr_closure(&mut self, expr: &'ast syn::ExprClosure) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        self.conditions
            .push(format!("closure {}", expr.inputs.to_token_stream()));
        visit::visit_expr_closure(self, expr);
        self.conditions.truncate(depth);
    }

    fn visit_expr_block(&mut self, expr: &'ast syn::ExprBlock) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        visit::visit_expr_block(self, expr);
        self.conditions.truncate(depth);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let old = std::mem::replace(&mut self.function, item.sig.ident.to_string());
        let depth = self.conditions.len();
        self.attributes(&item.attrs);
        visit::visit_item_fn(self, item);
        self.conditions.truncate(depth);
        self.function = old;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let old = std::mem::replace(&mut self.function, item.sig.ident.to_string());
        let depth = self.conditions.len();
        self.attributes(&item.attrs);
        visit::visit_impl_item_fn(self, item);
        self.conditions.truncate(depth);
        self.function = old;
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let depth = self.conditions.len();
        self.attributes(&item.attrs);
        visit::visit_item_mod(self, item);
        self.conditions.truncate(depth);
    }

    fn visit_expr_if(&mut self, expr: &'ast syn::ExprIf) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        self.visit_expr(&expr.cond);
        self.conditions
            .push(format!("if {}", expr.cond.to_token_stream()));
        self.visit_block(&expr.then_branch);
        self.conditions.pop();
        if let Some((_, branch)) = &expr.else_branch {
            self.conditions
                .push(format!("else {}", expr.cond.to_token_stream()));
            self.visit_expr(branch);
            self.conditions.pop();
        }
        self.conditions.truncate(depth);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let depth = self.conditions.len();
        self.attributes(&arm.attrs);
        // syn 3 carries a match guard inside the arm's pattern.
        let (pat, guard) = match &arm.pat {
            syn::Pat::Guard(guarded) => (&*guarded.pat, Some(&guarded.guard)),
            pat => (pat, None),
        };
        self.conditions
            .push(format!("arm {}", pat.to_token_stream()));
        if let Some(guard) = guard {
            self.conditions
                .push(format!("guard {}", guard.to_token_stream()));
        }
        visit::visit_arm(self, arm);
        self.conditions.truncate(depth);
    }

    fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
        let depth = self.conditions.len();
        self.attributes(&stmt.attrs);
        visit::visit_stmt_macro(self, stmt);
        self.conditions.truncate(depth);
    }

    fn visit_expr_macro(&mut self, expr: &'ast syn::ExprMacro) {
        let depth = self.conditions.len();
        self.attributes(&expr.attrs);
        visit::visit_expr_macro(self, expr);
        self.conditions.truncate(depth);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "spec_event")
        {
            let first = mac
                .tokens
                .clone()
                .into_iter()
                .next()
                .expect("spec_event needs a literal action");
            let literal: syn::LitStr = syn::parse_str(&first.to_string())
                .expect("spec_event action must be a string literal");
            self.sites.push(json!({
                "function": self.function, "action": literal.value(),
                "conditions": self.conditions,
            }));
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut rows = Vec::new();
    for path in std::env::args().skip(1) {
        for mut site in Sites::collect(&std::fs::read_to_string(&path)?)? {
            site["file"] = json!(path);
            rows.push(site);
        }
    }
    println!("{}", serde_json::to_string_pretty(&rows)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = r#"fn f() { spec_event!("m.Action", {}); }"#;

    #[test]
    fn test_callback_impl_cfg_is_recorded() {
        let source = include_str!("../../../umbra-platform/src/provider.rs");
        let without_cfg = source.replace(
            "#[cfg(feature = \"spec-trace\")]\nimpl Memory<'_>",
            "impl Memory<'_>",
        );
        assert_ne!(source, without_cfg);
        assert_ne!(
            Sites::collect(source).unwrap(),
            Sites::collect(&without_cfg).unwrap()
        );
    }

    #[test]
    fn test_receive_frame_local_cfg_is_recorded() {
        let source = include_str!("../../../umbra-core/src/provider/transport.rs");
        let without_cfg = source.replace(
            "#[cfg(feature = \"spec-trace\")]\n        let frame = {",
            "let frame = {",
        );
        assert_ne!(source, without_cfg);
        assert_ne!(
            Sites::collect(source).unwrap(),
            Sites::collect(&without_cfg).unwrap()
        );
    }

    #[test]
    fn test_memory_bounds_try_cfg_is_recorded() {
        let source = include_str!("../../../umbra-platform/src/provider.rs");
        let without_cfg = source.replace(
            "#[cfg(feature = \"spec-trace\")]\n        self.trace_result(bounds",
            "self.trace_result(bounds",
        );
        assert_ne!(source, without_cfg);
        assert_ne!(
            Sites::collect(source).unwrap(),
            Sites::collect(&without_cfg).unwrap()
        );
    }

    #[test]
    fn test_site_deleted() {
        assert_ne!(
            Sites::collect(SOURCE).unwrap(),
            Sites::collect("fn f() {}").unwrap()
        );
    }

    #[test]
    fn test_site_unknown_name() {
        assert_ne!(
            Sites::collect(SOURCE).unwrap(),
            Sites::collect(&SOURCE.replace("m.Action", "m.Unknown")).unwrap()
        );
    }

    #[test]
    fn test_site_cfg_profiles() {
        let source = r#"#[cfg(feature="spec-trace")] fn f() { spec_event!("m.Action", {}); }"#;
        assert!(!Sites::collect(source).unwrap()[0]["conditions"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_ne!(
            Sites::collect(source).unwrap(),
            Sites::collect(SOURCE).unwrap()
        );
    }

    #[test]
    fn test_site_comments_ignored() {
        let source = format!("// spec_event!(\"m.Fake\", {{}});\n{SOURCE}");
        assert_eq!(
            Sites::collect(&source).unwrap(),
            Sites::collect(SOURCE).unwrap()
        );
        let documented = format!("/// A comment.\n{SOURCE}");
        assert_eq!(
            Sites::collect(&documented).unwrap(),
            Sites::collect(SOURCE).unwrap()
        );
    }

    #[test]
    fn test_rejection_helper_call_deleted() {
        let source = r#"fn reject_callback() {
            spec_event!("routed-request.CallbackReplyReject", {});
        }
        fn read() { self.reject_callback(None, None, "invalid"); }"#;
        let deleted = source.replace("self.reject_callback(None, None, \"invalid\");", "");
        assert_ne!(
            Sites::collect(source).unwrap(),
            Sites::collect(&deleted).unwrap()
        );
    }

    #[test]
    fn test_runtime_filter_detected() {
        for source in [
            r#"fn f() { if enabled { spec_event!("m.Action", {}); } }"#,
            r#"fn f() { while enabled { spec_event!("m.Action", {}); } }"#,
            r#"fn f() { for x in selected { spec_event!("m.Action", {}); } }"#,
            r#"fn f() { let hidden = || { spec_event!("m.Action", {}); }; }"#,
        ] {
            assert_ne!(
                Sites::collect(source).unwrap(),
                Sites::collect(SOURCE).unwrap()
            );
        }
    }
}
