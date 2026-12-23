//! `snout skills` — the loader's CLI surface (RFC-121 binary execution
//! mode, folded into the framework binary). The model-facing tool family
//! lives separately at [`crate::tools::skills`]; this module is the
//! operator-facing surface.
//!
//! Four subcommands over the same `agenkitty-skills` library the runtime
//! embeds: `validate` judges skill directories/roots (exit 1 on spec
//! violations), `list` reports the catalog, `inspect` dumps one skill in
//! full, and `index` renders the exact level-1 prompt block the runtime
//! would inject.
//!
//! `--json` output is a versioned envelope (`"schema": "agenkitty-skills/v1"`
//! — the envelope's schema identity, unchanged by where the CLI lives) that
//! only evolves additively within v1. No default roots and no config
//! resolution here: the subcommand is a pure function over what it is
//! pointed at, unlike `run`/`doctor` which resolve project config.

mod cli;

pub use cli::{JSON_SCHEMA_TAG, SkillsArgs, execute, run};
