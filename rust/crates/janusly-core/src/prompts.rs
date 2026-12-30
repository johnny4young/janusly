use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub const PROMPT_NAME_MAX_LEN: usize = 128;
pub const PROMPT_DESCRIPTION_MAX_CHARS: usize = 2000;
pub const PROMPT_TEMPLATE_MAX_BYTES: usize = 32_000;
pub const MAX_VARIABLES: usize = 64;
pub const MAX_VARIABLE_DEFAULT_BYTES: usize = 8 * 1024;
pub const MAX_VARIABLE_DEFAULTS_BYTES: usize = 64 * 1024;

static PROMPT_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$").unwrap());

static VARIABLE_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").unwrap());

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PromptVariable {
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default: String,
}

fn is_false(b: &bool) -> bool {
    !*b
}

pub fn validate_prompt_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty()
        || name.chars().count() > PROMPT_NAME_MAX_LEN
        || !PROMPT_NAME_PATTERN.is_match(name)
    {
        return Err(format!(
            "prompt name must be 1..{PROMPT_NAME_MAX_LEN} characters, start with a letter or number, and contain only letters, numbers, dot, underscore, or hyphen"
        ));
    }
    Ok(())
}

pub fn decode_variables(raw: &[u8]) -> Result<Vec<PromptVariable>, String> {
    let trimmed = std::str::from_utf8(raw)
        .map_err(|e| format!("variables must be an array of {{name, required?, default?}}: {e}"))?
        .trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed == "null" {
        return Err("variables must be an array".to_owned());
    }
    let declared: Vec<PromptVariable> = serde_json::from_str(trimmed)
        .map_err(|e| format!("variables must be an array of {{name, required?, default?}}: {e}"))?;
    validate_variables(&declared)?;
    Ok(declared)
}

pub fn validate_variables(declared: &[PromptVariable]) -> Result<(), String> {
    if declared.len() > MAX_VARIABLES {
        return Err(format!(
            "variables supports at most {MAX_VARIABLES} entries"
        ));
    }
    let mut seen = HashSet::with_capacity(declared.len());
    let mut total_defaults = 0usize;
    for var in declared {
        if !VARIABLE_NAME_PATTERN.is_match(&var.name) {
            return Err(
                "variable names must contain 1..64 letters, numbers, dots, underscores, or hyphens"
                    .to_owned(),
            );
        }
        if !seen.insert(var.name.as_str()) {
            return Err(format!(
                "variable {:?} is declared more than once",
                var.name
            ));
        }
        if var.default.len() > MAX_VARIABLE_DEFAULT_BYTES {
            return Err(format!(
                "variable {:?} default exceeds {MAX_VARIABLE_DEFAULT_BYTES} bytes",
                var.name
            ));
        }
        total_defaults += var.default.len();
        if total_defaults > MAX_VARIABLE_DEFAULTS_BYTES {
            return Err(format!(
                "variable defaults exceed {MAX_VARIABLE_DEFAULTS_BYTES} bytes in total"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_name_and_variables_validation_matches_contract() {
        assert!(validate_prompt_name("triage-v1.0_a").is_ok());
        assert!(validate_prompt_name(".hidden").is_err());
        assert!(validate_prompt_name("").is_err());

        let vars =
            decode_variables(br#"[{"name":"tone","required":true,"default":"calm"}]"#).unwrap();
        assert_eq!(vars.len(), 1);
        assert_eq!(vars[0].name, "tone");
        assert!(decode_variables(b"null").is_err());
        assert!(decode_variables(br#"[{"name":"a","extra":1}]"#).is_err());
        assert!(decode_variables(br#"[{"name":"dup"},{"name":"dup"}]"#).is_err());
    }
}
