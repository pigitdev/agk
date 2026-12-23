use std::sync::Arc;

use anyhow::Result;
use snout::server::{AgenkitBuilder, ModelRegistry};
use snout_agent::config::WebConfigSection;
use snout_core::ModelRef;

use super::{ProviderArg, ProviderEnvFile, model_catalogue};
use crate::tools::provider_web::{
    ProviderWeb, RESEARCH_START, RESEARCH_STATUS, ResearchStatusTool, SearchTool,
    StartResearchTool, WEB_SEARCH, WebApi,
};
use crate::tools::web_search_lessons::SearchLessons;

pub(super) struct WebTools {
    client: Option<ProviderWeb>,
    search: bool,
    research: bool,
}

impl WebTools {
    pub(super) fn install(self, mut builder: AgenkitBuilder) -> (AgenkitBuilder, Vec<String>) {
        let mut ids = Vec::new();
        if let Some(client) = self.client {
            if self.search {
                builder = builder.tool(SearchTool(client.clone()));
                ids.push(WEB_SEARCH.to_owned());
            }
            if self.research {
                builder = builder
                    .tool(StartResearchTool(client.clone()))
                    .tool(ResearchStatusTool(client));
                ids.extend([RESEARCH_START.to_owned(), RESEARCH_STATUS.to_owned()]);
            }
        }
        (builder, ids)
    }
}

pub(super) fn provider_tools(
    provider: ProviderArg,
    env: &ProviderEnvFile,
    model: &str,
    tools: &[String],
    limits: WebConfigSection,
    registry: &Arc<ModelRegistry>,
) -> Result<WebTools> {
    let choices = tools
        .iter()
        .flat_map(|entry| entry.split(','))
        .map(str::trim)
        .collect::<Vec<_>>();
    let selected = |id| choices.is_empty() || choices.contains(&id);
    let search = selected(WEB_SEARCH);
    let research =
        provider == ProviderArg::Gemini && (selected(RESEARCH_START) || selected(RESEARCH_STATUS));
    if matches!(provider, ProviderArg::Mock | ProviderArg::Compatible)
        || choices.iter().any(|id| id.eq_ignore_ascii_case("none"))
        || !(search || research)
    {
        return Ok(WebTools {
            client: None,
            search: false,
            research: false,
        });
    }
    // Tool endpoints are selected by the host, never by tool arguments.
    let (api, default_base) = match provider {
        ProviderArg::Gemini => (WebApi::Gemini, snout_oai::GEMINI_BASE_URL),
        ProviderArg::Anthropic => (WebApi::Anthropic, snout_anthropic::DEFAULT_BASE_URL),
        ProviderArg::OpenAi => (WebApi::OpenAi, snout_oai::DEFAULT_BASE_URL),
        ProviderArg::OpenRouter => (WebApi::OpenRouter, model_catalogue::OPENROUTER_BASE_URL),
        ProviderArg::Qwen => (WebApi::Qwen, ""),
        ProviderArg::Mock | ProviderArg::Compatible => {
            unreachable!("mock and compatible servers expose no provider web tools")
        }
    };
    // `[web] search_model` names one of the provider's models; unset, the
    // session's chat model searches.
    let namespace = provider.model_namespace();
    let model = match limits.search_model.as_deref() {
        Some(search) if search.starts_with(&format!("{namespace}/")) => ModelRef::new(search),
        Some(search) => ModelRef::new(format!("{namespace}/{search}")),
        None => ModelRef::new(model),
    };
    let configured = provider.configured_base_url(env);
    let base = configured.as_deref().unwrap_or(default_base);
    let chosen = limits.search_model.is_some();
    let mut client = ProviderWeb::new(api, base, model.model(), env.key(provider)?)?
        .with_limits(limits)
        .with_models(Arc::clone(registry), model.clone());
    // Unless `[web]` chose the model, a session model that does not search
    // hands the search to another model of the plan, learned per endpoint.
    if !chosen {
        let lessons = model_catalogue::web_search_path(base)
            .map(SearchLessons::from_file)
            .unwrap_or_default();
        client = client.with_search_lessons(lessons);
    }
    Ok(WebTools {
        client: Some(client),
        search,
        research,
    })
}
