//! Role to backend. Core code asks for a role and never names a provider.

use std::collections::HashMap;
use std::sync::Arc;

use crate::backends::{self, effort};
use crate::config::Config;
use crate::permissions::check_agent;
use crate::protocol::{AgentBackend, ModelBackend, Role};
use crate::{Error, Result};

/// Whether the name is that of a model, and not that of an agent.
pub(super) fn is_model(name: &str) -> bool {
    name.contains('/')
}

/// Why somebody else than usual leads a turn: the message names only this one.
pub(super) const NAMED: &str = "named_for_this_turn";

/// What does the work for a session: a model Varuna drives, or a vendor agent it delegates to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Model(String),
    Agent(String),
}

impl Target {
    pub fn parse(spec: &str) -> Result<Self> {
        let spec = spec.trim();
        if is_model(spec) {
            return Ok(Self::Model(spec.into()));
        }
        if backends::agent(spec).is_some() {
            return Ok(Self::Agent(spec.into()));
        }
        let agents: Vec<String> = backends::agents()
            .iter()
            .map(|a| a.id().to_string())
            .collect();
        Err(Error::Config(format!(
            "unknown model '{spec}'. Use provider/model (for example ollama/qwen3) or an agent: {}",
            agents.join(", ")
        )))
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Model(s) | Self::Agent(s) => s,
        }
    }
}

#[derive(Clone)]
pub struct Router {
    config: Config,
    main: Target,
    /// The model that the user named for the turn that runs. No other one does its work.
    pub(super) named: Option<String>,
    /// The variable whose key the main model was found by, when the user chose no model.
    stray: Option<String>,
    built: HashMap<String, Arc<dyn ModelBackend>>,
    /// Stands in for the providers of whoever runs the tests.
    #[cfg(test)]
    pub(super) usable: Vec<String>,
}

impl Router {
    /// Uses `config.model`, else the first model that can run, else the first installed agent.
    pub async fn new(config: Config) -> Result<Self> {
        let (main, stray) = match &config.model {
            Some(spec) => (Target::parse(spec)?, None),
            None => default_target(&config).await?,
        };
        Ok(Self {
            config,
            main,
            named: None,
            stray,
            built: HashMap::new(),
            #[cfg(test)]
            usable: Vec::new(),
        })
    }

    pub fn main(&self) -> &Target {
        &self.main
    }

    pub fn set_main(&mut self, target: Target) {
        // Another effort for the same model is no choice of the model.
        let same = effort::split(target.label()).0 == effort::split(self.main.label()).0;
        self.stray = self.stray.take().filter(|_| same);
        self.main = target;
        self.forget();
    }

    /// Why this model takes a turn. The first time, it also names a key that only happened to be there.
    pub(super) fn trigger(&mut self, spec: &str) -> String {
        if self.named.is_some() {
            return NAMED.into();
        }
        let found = self.stray.take_if(|_| spec == self.main.label());
        found.map_or("default".into(), |variable| format!("env:{variable}"))
    }

    /// Build every model anew on its next use. A built one keeps the key it was built with.
    pub fn forget(&mut self) {
        self.built.clear();
    }

    /// Register a ready backend under its spec. Tests use this for fakes.
    pub fn insert(&mut self, spec: &str, backend: Arc<dyn ModelBackend>) {
        self.built.insert(spec.into(), backend);
    }

    /// The model for a step. An agent can never be chosen here: it owns whole tasks only.
    pub async fn for_role(&mut self, role: Role) -> Result<(String, Arc<dyn ModelBackend>)> {
        let chosen = self.named.as_ref().or(self.config.roles.get(&role));
        let spec = match (chosen, &self.main) {
            (Some(spec), _) => spec.clone(),
            (None, Target::Model(spec)) => spec.clone(),
            (None, Target::Agent(id)) => {
                return Err(Error::Config(format!(
                    "'{id}' runs whole tasks, not single steps. Set a provider/model"
                )));
            }
        };
        if !spec.contains('/') {
            return Err(Error::Config(format!(
                "roles.{role:?} = \"{spec}\" is an agent. Roles need a provider/model"
            )));
        }
        let backend = self.get(&spec).await?;
        Ok((spec, backend))
    }

    /// The stronger model, only when the user configured one and it is not the one in use.
    pub async fn escalation(&mut self, current: &str) -> Option<(String, Arc<dyn ModelBackend>)> {
        let spec = self
            .config
            .roles
            .get(&Role::Escalate)
            .filter(|s| self.named.is_none() && *s != current && s.contains('/'))?
            .clone();
        self.get(&spec).await.ok().map(|b| (spec, b))
    }

    /// Another provider that can run now, after those of the `tried` models stayed unavailable. Only a local
    /// model or a provider the user named in the config: a key lying around is not permission to spend on it.
    /// When `offline`, only a local model: every provider needs the network that is gone.
    pub async fn fallback(
        &mut self,
        tried: &[String],
        offline: bool,
    ) -> Option<(String, Arc<dyn ModelBackend>)> {
        let provider = |spec: &str| spec.split('/').next().unwrap_or(spec).to_owned();
        #[cfg(not(test))]
        let usable = backends::model::usable(&self.config).await;
        #[cfg(test)]
        let usable = self.usable.clone();
        for spec in usable {
            let other = provider(&spec);
            if tried.iter().any(|spec| provider(spec) == other) {
                continue;
            }
            if let Ok(backend) = self.get(&spec).await
                && (backend.capabilities().local
                    || !offline && names_provider(&self.config, &other))
            {
                return Some((spec, backend));
            }
        }
        None
    }

    async fn get(&mut self, spec: &str) -> Result<Arc<dyn ModelBackend>> {
        if let Some(backend) = self.built.get(spec) {
            return Ok(backend.clone());
        }
        let backend = backends::model::build(spec, &self.config).await?;
        self.built.insert(spec.into(), backend.clone());
        Ok(backend)
    }
}

/// Whether the user mentioned this provider themselves, in `providers` or in a role.
fn names_provider(config: &Config, provider: &str) -> bool {
    config.providers.contains_key(provider)
        || config
            .roles
            .values()
            .any(|spec| spec.split('/').next() == Some(provider))
}

/// And the variable that it was found by, if that is all that speaks for it.
async fn default_target(config: &Config) -> Result<(Target, Option<String>)> {
    if let Some(spec) = backends::model::preferred(config).await {
        return Ok((Target::Model(spec), None));
    }
    let deny = &config.permissions.deny;
    let usable = |a: &Arc<dyn AgentBackend>| a.available() && check_agent(a.id(), deny).is_ok();
    if let Some(agent) = backends::agents().into_iter().find(usable) {
        return Ok((Target::Agent(agent.id().into()), None));
    }
    // A key that may be there for another program: better than nothing.
    if let Some((spec, variable)) = backends::model::stray(config).await {
        return Ok((Target::Model(spec), Some(variable)));
    }
    Err(Error::Credential(
        "nothing to run. Add a key with `varuna auth add <provider>`, start Ollama, or install and sign in to claude or codex"
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_key_that_happened_to_be_there_is_named_once_and_only_for_its_model() {
        let found = async || {
            let config = Config {
                model: Some("groq/m".into()),
                ..Config::default()
            };
            let mut router = Router::new(config).await.unwrap();
            router.stray = Some("GROQ_API_KEY".into());
            router
        };
        let mut router = found().await;
        assert_eq!(router.trigger("openai/m"), "default", "a role of its own");
        router.set_main(Target::Model("groq/m:high".into()));
        assert_eq!(router.trigger("groq/m:high"), "env:GROQ_API_KEY");
        assert_eq!(router.trigger("groq/m:high"), "default");

        let mut router = found().await;
        router.set_main(Target::Model("openai/m".into()));
        assert_eq!(router.trigger("openai/m"), "default", "the user chose it");
    }

    #[test]
    fn only_a_provider_the_user_named_may_be_paid_as_a_fallback() {
        let mut config = Config::default();
        config
            .roles
            .insert(Role::Escalate, "anthropic/claude-opus-5-6".into());
        config
            .providers
            .insert("deepseek".into(), Default::default());
        let named = |provider| names_provider(&config, provider);
        assert_eq!(
            [named("anthropic"), named("deepseek"), named("openai")],
            [true, true, false]
        );
    }
}
