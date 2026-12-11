use std::collections::BTreeSet;
use std::time::Duration;

use agk::server::{
    Model, ModelRegistry, RefreshFailureReason, RefreshReport, RefreshSourceKind, ThinkingStyle,
};
use agk_core::ModelRef;
use anyhow::{Context, Result};
use clap::Args;
use serde_json::Value;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{ProviderArg, ProviderOptions, effort_options, model_catalogue, model_entries};

#[derive(Debug, Args)]
pub(super) struct ModelsArgs {
    #[command(flatten)]
    provider: ProviderOptions,
    /// Fetch and save the catalogue now. Report results on stderr (up to 30 seconds).
    #[arg(long)]
    refresh: bool,
    /// Include every model reported by the provider, newest first.
    #[arg(long)]
    all: bool,
    /// Render a terminal-width table instead of JSON.
    #[arg(long)]
    table: bool,
}

pub(super) async fn run(args: ModelsArgs) -> Result<()> {
    let mut options = args.provider;
    let provider = options.provider();
    let env = options.read_env_file()?;
    if args.refresh {
        let key = if provider == ProviderArg::Mock {
            None
        } else {
            Some(env.key(provider).ok().with_context(|| {
                format!(
                    "No API key for {}. Run `agk auth set {}` to add one.",
                    provider.display_name(),
                    provider.model_namespace()
                )
            })?)
        };
        let catalogue = model_catalogue::build(&options, &env, key);
        let saved: BTreeSet<_> = catalogue
            .registry
            .provider_models(provider.model_namespace())
            .into_iter()
            .map(|model| model.id.to_string())
            .collect();
        match tokio::time::timeout(Duration::from_secs(30), catalogue.registry.refresh()).await {
            Ok(report) => print_report(&catalogue, provider, &saved, report),
            Err(_) => anyhow::bail!(
                "Couldn't reach {}: refresh timed out",
                provider.display_name()
            ),
        }
        options.registry = Some(catalogue.registry);
    } else {
        model_catalogue::initialize_short(&mut options).await;
    }
    let registry = model_catalogue::registry(&options, &env);
    let entries = if args.all {
        let default = options.models(&env)?.into_iter().next();
        let mut models = registry.provider_models(provider.model_namespace());
        models.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });
        models.dedup_by(|a, b| a.id == b.id);
        models
            .iter()
            .map(|model| {
                let id = model.id.as_str();
                entry(&registry, id, default.as_deref() == Some(id))
            })
            .collect()
    } else {
        if options.allow_model.is_empty() && options.model.is_none() {
            model_catalogue::add_discovered(&mut options);
        }
        model_entries(&options)?
    };

    if args.table {
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|width| width.parse().ok())
            .filter(|&width| width > 0)
            .or_else(|| {
                crossterm::terminal::size()
                    .ok()
                    .map(|(width, _)| usize::from(width))
            })
            .unwrap_or(120);
        let rows = entries
            .iter()
            .filter_map(|row| row["id"].as_str())
            .map(|id| table_row(id, registry.lookup(&ModelRef::new(id)).as_deref()));
        print!("{}", table(rows, width));
    } else {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    }
    Ok(())
}

pub(super) fn entry(registry: &ModelRegistry, id: &str, default: bool) -> Value {
    let alias = ModelRef::new(id);
    let newer: Vec<_> = registry
        .newer_than(&alias)
        .into_iter()
        .map(|model| model.id)
        .collect();
    serde_json::json!({
        "id": id,
        "default": default,
        "effort_options": effort_options(registry, id),
        "metadata": registry.lookup(&alias),
        "newer": newer,
    })
}

fn print_report(
    catalogue: &model_catalogue::Catalogue,
    provider: ProviderArg,
    saved: &BTreeSet<String>,
    report: RefreshReport,
) {
    let models = catalogue
        .registry
        .provider_models(provider.model_namespace());
    let priced = models
        .iter()
        .filter(|model| model.pricing.is_some())
        .count();
    let new: BTreeSet<_> = models
        .iter()
        .map(|model| model.id.as_str())
        .filter(|id| !saved.contains(*id))
        .collect();
    eprintln!(
        "{} models, {} priced. {} new since the saved list.",
        models.len(),
        priced,
        new.len()
    );
    for id in new {
        eprintln!("  {id}");
    }
    let mut failures = BTreeSet::new();
    if catalogue.provider_unavailable {
        failures.insert(format!(
            "Couldn't reach {}: invalid or missing model endpoint",
            provider.display_name()
        ));
    }
    if catalogue.cache_unavailable {
        failures.insert("Couldn't save model cache: cache path unavailable".to_owned());
    }
    for failure in report.failures {
        let (source, reason) = match failure.kind {
            RefreshSourceKind::Cache => {
                failures.insert("Couldn't save model cache: write failed".to_owned());
                continue;
            }
            RefreshSourceKind::Model => (&catalogue.model_sources, failure.reason),
            RefreshSourceKind::Price => (&catalogue.price_sources, failure.reason),
        };
        let name = failure
            .index
            .and_then(|index| source.get(index))
            .copied()
            .unwrap_or("source");
        let reason = match reason {
            RefreshFailureReason::Timeout => "timed out",
            RefreshFailureReason::SourceError => "request failed",
            RefreshFailureReason::TooManyEntries => "too many entries",
            RefreshFailureReason::InvalidEntry => "invalid entry",
            RefreshFailureReason::CacheWrite => "write failed",
        };
        let action = if name == "price file" {
            "read"
        } else {
            "reach"
        };
        failures.insert(format!("Couldn't {action} {name}: {reason}"));
    }
    for failure in failures {
        eprintln!("{failure}");
    }
}

const HEADERS: [&str; 9] = [
    "ID",
    "Context",
    "Max output",
    "Thinking",
    "Vision",
    "PDF",
    "Input $/M",
    "Output $/M",
    "Created",
];

fn table_row(id: &str, model: Option<&Model>) -> [String; HEADERS.len()] {
    let tokens = |value: Option<u32>| value.map(|value| value.to_string()).unwrap_or_else(unknown);
    let capability = |value| {
        match value {
            Some(true) => "yes",
            Some(false) => "no",
            None => "-",
        }
        .to_owned()
    };
    let rates = |pick: fn(&agk::server::PriceTier) -> Option<f64>| {
        let Some(pricing) = model.and_then(|model| model.pricing.as_ref()) else {
            return unknown();
        };
        if !pricing.tiers.iter().any(|tier| pick(tier).is_some()) {
            return unknown();
        }
        pricing
            .tiers
            .iter()
            .map(|tier| {
                pick(tier)
                    .map(|rate| rate.to_string())
                    .unwrap_or_else(unknown)
            })
            .collect::<Vec<_>>()
            .join("/")
    };
    [
        id.to_owned(),
        tokens(model.and_then(|model| model.context_window)),
        tokens(model.and_then(|model| model.max_output)),
        match model.and_then(|model| model.thinking_style) {
            Some(ThinkingStyle::Adaptive) => "adaptive",
            Some(ThinkingStyle::Budget) => "budget",
            None => "-",
        }
        .to_owned(),
        capability(model.and_then(|model| model.vision)),
        capability(model.and_then(|model| model.pdf_input)),
        rates(|tier| tier.input),
        rates(|tier| tier.output),
        model
            .and_then(|model| model.created_at)
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .map(|date| date.format("%Y-%m-%d").to_string())
            .unwrap_or_else(unknown),
    ]
}

fn unknown() -> String {
    "-".to_owned()
}

fn table(rows: impl Iterator<Item = [String; HEADERS.len()]>, width: usize) -> String {
    let mut widths = HEADERS.map(str::len);
    let rows: Vec<_> = std::iter::once(HEADERS.map(str::to_owned))
        .chain(rows)
        .collect();
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    let mut column_count = widths.len();
    while column_count > 1
        && widths[..column_count].iter().sum::<usize>() + 2 * (column_count - 1) > width
    {
        column_count -= 1;
    }
    widths[0] = widths[0].min(width);
    let mut output = String::new();
    for row in rows {
        for (index, cell) in row.iter().enumerate().take(column_count) {
            if index > 0 {
                output.push_str("  ");
            }
            let mut used = 0;
            for ch in cell.chars() {
                let next = used + ch.width().unwrap_or(0);
                if next > widths[index] {
                    break;
                }
                output.push(ch);
                used = next;
            }
            if index + 1 < column_count {
                output.extend(std::iter::repeat_n(' ', widths[index] - used));
            }
        }
        output.push('\n');
    }
    output
}
