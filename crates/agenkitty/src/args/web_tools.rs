use agk::server::AgenkitBuilder;
use agk_core::ModelRef;
use anyhow::Result;

use super::{ProviderArg, ProviderEnvFile, model_catalogue};
use crate::tools::provider_web::{
    ProviderWeb, RESEARCH_START, RESEARCH_STATUS, ResearchStatusTool, SearchTool,
    StartResearchTool, WEB_SEARCH, WebApi,
};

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
    if provider == ProviderArg::Mock
        || choices.iter().any(|id| id.eq_ignore_ascii_case("none"))
        || !(search || research)
    {
        return Ok(WebTools {
            client: None,
            search: false,
            research: false,
        });
    }
    let model = ModelRef::new(model);
    // Tool endpoints are selected by the host, never by tool arguments.
    // Gemini and Qwen can chat with models that lack provider-native search;
    // use their documented Flash search models for the explicit tool calls.
    let (api, default_base, search_model) = match provider {
        ProviderArg::Gemini => (WebApi::Gemini, agk_oai::GEMINI_BASE_URL, "gemini-3.8-flash"),
        ProviderArg::Anthropic => (
            WebApi::Anthropic,
            agk_anthropic::DEFAULT_BASE_URL,
            model.model(),
        ),
        ProviderArg::OpenAi => (WebApi::OpenAi, agk_oai::DEFAULT_BASE_URL, "gpt-5.4-mini"),
        ProviderArg::OpenRouter => (
            WebApi::OpenRouter,
            model_catalogue::OPENROUTER_BASE_URL,
            model.model(),
        ),
        ProviderArg::Qwen => (WebApi::Qwen, "", "qwen3.8-flash"),
        ProviderArg::Mock => unreachable!("mock exposes no provider web tools"),
    };
    let configured = provider.configured_base_url(env);
    let base = configured.as_deref().unwrap_or(default_base);
    let client = ProviderWeb::new(api, base, search_model, env.key(provider)?)?;
    Ok(WebTools {
        client: Some(client),
        search,
        research,
    })
}
