use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use tracing::{debug, info, warn};
use yaml_rust2::YamlLoader;

use crate::parser::{self, FileChange};
use crate::reviewer::ReviewComment;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub description: String,
    pub severity: String,
    pub category: String,
    #[serde(rename = "type")]
    pub rule_type: RuleType,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum RuleType {
    #[serde(rename = "regex")]
    Regex { pattern: String },
    #[serde(rename = "ast")]
    Ast {
        language: String,
        query: String,
    },
}

#[derive(Clone, Debug)]
pub struct RuleSet {
    rules: Vec<CompiledRule>,
}

#[derive(Clone, Debug)]
struct CompiledRule {
    meta: Rule,
    regex: Option<Regex>,
}

impl RuleSet {
    pub fn load_from_file(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let content = fs::read_to_string(path)?;
        Self::load_from_str(&content)
    }

    pub fn load_from_str(content: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let docs = YamlLoader::load_from_str(content)?;
        let doc = match docs.first() {
            Some(d) => d,
            None => return Ok(RuleSet { rules: Vec::new() }),
        };

        let rules_yaml = match doc["rules"].as_vec() {
            Some(v) => v,
            None => return Ok(RuleSet { rules: Vec::new() }),
        };

        let mut compiled = Vec::new();

        for rule_yaml in rules_yaml {
            let id = rule_yaml["id"].as_str().unwrap_or("unknown").to_string();
            let name = rule_yaml["name"].as_str().unwrap_or("").to_string();
            let description = rule_yaml["description"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let severity = rule_yaml["severity"]
                .as_str()
                .unwrap_or("info")
                .to_string();
            let category = rule_yaml["category"]
                .as_str()
                .unwrap_or("style")
                .to_string();

            let rule_type_str = rule_yaml["type"].as_str().unwrap_or("regex");

            let (rule_type, regex) = if rule_type_str == "ast" {
                let language = rule_yaml["language"]
                    .as_str()
                    .unwrap_or("rust")
                    .to_string();
                let query = rule_yaml["query"].as_str().unwrap_or("").to_string();
                (RuleType::Ast { language, query }, None)
            } else {
                let pattern = rule_yaml["pattern"].as_str().unwrap_or("").to_string();
                let regex = Regex::new(&pattern).ok();
                if regex.is_none() {
                    warn!("Invalid regex pattern in rule '{}': {}", id, pattern);
                }
                (RuleType::Regex { pattern }, regex)
            };

            compiled.push(CompiledRule {
                meta: Rule {
                    id,
                    name,
                    description,
                    severity,
                    category,
                    rule_type,
                },
                regex,
            });
        }

        info!("Loaded {} rules", compiled.len());
        Ok(RuleSet { rules: compiled })
    }

    pub fn match_rules(&self, _diff: &str, files: &[FileChange]) -> Vec<ReviewComment> {
        let mut comments = Vec::new();

        for rule in &self.rules {
            match &rule.meta.rule_type {
                RuleType::Regex { .. } => {
                    if let Some(ref regex) = rule.regex {
                        for file in files {
                            for (line_idx, line) in file.content.lines().enumerate() {
                                if regex.is_match(line) {
                                    comments.push(ReviewComment {
                                        category: rule.meta.category.clone(),
                                        severity: rule.meta.severity.clone(),
                                        file: file.filename.clone(),
                                        line: Some(line_idx + 1),
                                        message: rule.meta.description.clone(),
                                        source: "rule".to_string(),
                                        suggested_fix: None,
                                        fix_id: None,
                                    });
                                }
                            }
                        }
                    }
                }
                RuleType::Ast { language, query } => {
                    for file in files {
                        if file.language != *language {
                            continue;
                        }
                        let ast_matches =
                            parser::query_ast_patterns(&file.content, language, query);
                        for ctx in ast_matches {
                            comments.push(ReviewComment {
                                category: rule.meta.category.clone(),
                                severity: rule.meta.severity.clone(),
                                file: file.filename.clone(),
                                line: Some(ctx.start_line),
                                message: format!(
                                    "{} (matched: {} at lines {}-{})",
                                    rule.meta.description, ctx.name, ctx.start_line, ctx.end_line
                                ),
                                source: "rule".to_string(),
                                suggested_fix: None,
                                fix_id: None,
                            });
                        }
                    }
                }
            }
        }

        debug!("Rule engine found {} matches", comments.len());
        comments
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }
}
