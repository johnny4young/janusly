//! Answers the `catalog()` calls of expressions and templates.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use janusly_core::dag_exec::{
    RenderOptions, mask_persistence_only_refs, render_template_with_redactions,
};
use janusly_core::grammar::{
    CatalogAnswers, CatalogRef, Scope, evaluate_expression, validate_stored_expression,
};
use janusly_core::workflow::Workflow;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};

use crate::routes::org_catalog::{LookupError, lookup_coalesce, lookup_coalesce_on};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the catalog is read. Inside a transaction it must be the connection
/// of that transaction: waiting for a second one can starve the pool.
pub(crate) enum CatalogDb<'a> {
    Pool(&'a PgPool),
    Tx(&'a mut PgConnection),
}

/// The catalog could not be read, which says nothing about the entry.
#[derive(Debug)]
pub(crate) struct CatalogUnavailable(&'static str);

impl fmt::Display for CatalogUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// One organization's catalog as one evaluation, or one series of them, sees
/// it: a repeated lookup keeps its first answer.
pub(crate) struct CatalogSession<'a> {
    db: CatalogDb<'a>,
    org_id: &'a str,
    answers: CatalogAnswers,
}

impl<'a> CatalogSession<'a> {
    pub(crate) fn new(db: CatalogDb<'a>, org_id: &'a str) -> Self {
        Self {
            db,
            org_id,
            answers: CatalogAnswers::default(),
        }
    }

    /// Runs `eval` again after each lookup it turns out to need.
    pub(crate) async fn run<T>(
        &mut self,
        eval: impl Fn(&CatalogAnswers) -> T,
    ) -> Result<T, CatalogUnavailable> {
        loop {
            let result = eval(&self.answers);
            let Some(call) = self.answers.take_missing() else {
                return Ok(result);
            };
            let answer = self.fetch(&call).await?;
            self.answers.insert(call, answer);
        }
    }

    async fn fetch(
        &mut self,
        (slug, key, path): &CatalogRef,
    ) -> Result<Result<Option<Value>, String>, CatalogUnavailable> {
        let keys = [key.as_str()];
        let org_id = self.org_id;
        let lookup = async {
            match &mut self.db {
                CatalogDb::Pool(pool) => lookup_coalesce(pool, org_id, slug, &keys, path).await,
                CatalogDb::Tx(tx) => lookup_coalesce_on(tx, org_id, slug, &keys, path).await,
            }
        };
        match tokio::time::timeout(LOOKUP_TIMEOUT, lookup).await {
            Ok(Ok(found)) => Ok(Ok(found.found.then_some(found.value))),
            Ok(Err(LookupError::Validation(err))) => Ok(Err(err.to_string())),
            Ok(Err(LookupError::Db)) => Err(CatalogUnavailable("catalog lookup failed")),
            Err(_) => Err(CatalogUnavailable("catalog lookup failed: timeout")),
        }
    }
}

/// An incoming edge without a condition, or with a true one, lets the node run.
/// The inner error is an unparsable condition with no other edge that allows it.
pub(crate) async fn edge_allows_run(
    catalog: &mut CatalogSession<'_>,
    wf: &Workflow,
    node_id: &str,
    run_context: &Value,
) -> Result<Result<bool, String>, CatalogUnavailable> {
    let mut incoming = 0usize;
    let mut invalid: Option<String> = None;
    for edge in wf.edges.iter().filter(|edge| edge.to == node_id) {
        incoming += 1;
        if edge.condition.is_empty() {
            return Ok(Ok(true));
        }
        let check = validate_stored_expression(&edge.condition);
        if check.syntax_error() {
            invalid.get_or_insert(check.message);
            continue;
        }
        let result = catalog
            .run(|answers| {
                let scope = Scope {
                    context: run_context.clone(),
                    inputs: json!({}),
                    template_values: None,
                    catalog: Some(answers),
                    catalog_refused: None,
                };
                evaluate_expression(&edge.condition, &scope)
            })
            .await?;
        match result {
            Ok(true) => return Ok(Ok(true)),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(node_id, error, "edge condition evaluation failed");
            }
        }
    }
    Ok(match invalid {
        Some(message) => Err(message),
        None => Ok(incoming == 0),
    })
}

pub(crate) async fn project_declared_outputs(
    catalog: &mut CatalogSession<'_>,
    spec: &BTreeMap<String, String>,
    run_context: &Value,
    run_input: &Value,
) -> Result<Value, CatalogUnavailable> {
    let scope = json!({ "context": run_context, "inputs": run_input });
    let mut out = Map::new();
    for (name, template) in spec {
        let masked = Value::String(mask_persistence_only_refs(template));
        let rendered = catalog
            .run(|answers| {
                let opts = RenderOptions {
                    catalog: Some(answers),
                    ..RenderOptions::default()
                };
                render_template_with_redactions(&masked, &scope, &opts)
            })
            .await?;
        let value = rendered.map_or_else(|_| Value::String(String::new()), |r| r.rendered);
        out.insert(name.clone(), value);
    }
    Ok(Value::Object(out))
}
