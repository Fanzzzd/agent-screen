use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{Health, Scope};

/// One record as the database holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub value: String,
    pub sealed: bool,
    pub updated_ms: i64,
}

/// One database, for `dump`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeDump {
    pub scope: Scope,
    /// None in memory.
    pub path: Option<PathBuf>,
    pub health: Health,
    pub version: Option<i64>,
    pub rows: Vec<Row>,
}

/// Every record of both databases, and how each database is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dump {
    pub scopes: Vec<ScopeDump>,
}

impl Dump {
    /// The worst of the databases' health.
    pub fn health(&self) -> Health {
        let rank = |h: Health| match h {
            Health::Missing => 0,
            Health::Ok => 1,
            Health::Recovered => 2,
            Health::Unreadable => 3,
            Health::Volatile => 4,
        };
        self.scopes
            .iter()
            .map(|s| s.health)
            .max_by_key(|&h| rank(h))
            .unwrap_or(Health::Missing)
    }

    /// Values that are JSON show as JSON; any other text as a string.
    pub fn to_json(&self) -> Value {
        json!({
            "health": self.health().as_str(),
            "scopes": self.scopes.iter().map(|s| json!({
                "scope": s.scope.as_str(),
                "path": s.path.as_ref().map(|p| p.display().to_string()),
                "health": s.health.as_str(),
                "version": s.version,
                "rows": s.rows.iter().map(|r| json!({
                    "key": r.key,
                    "value": serde_json::from_str::<Value>(&r.value)
                        .unwrap_or_else(|_| Value::String(r.value.clone())),
                    "sealed": r.sealed,
                    "updatedMs": r.updated_ms,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }
}
