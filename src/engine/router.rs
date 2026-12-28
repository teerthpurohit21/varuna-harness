//! Role to backend. Core code asks for a role and never names a provider.

use std::collections::HashMap;
use std::sync::Arc;

use crate::backends;
use crate::config::Config;
use crate::permissions::check_agent;
use crate::protocol::{AgentBackend, ModelBackend, Role};
use crate::{Error, Result};

/// What does the work for a session: a model Varuna drives, or a vendor agent it delegates to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Model(String),
    Agent(String),
}

impl Target {
    pub fn parse(spec: &str) -> Result<Self> {
        let spec = spec.trim();
        if spec.contains('/') {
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

pub struct Router {
    config: Config,
    main: Target,
    built: HashMap<String, Arc<dyn ModelBackend>>,
    /// Stands in for the providers of whoever runs the tests.
    #[cfg(test)]
    pub(super) usable: Vec<String>,
}

impl Router {
    /// Uses `config.model`, else the first model that can run, else the first installed agent.
    pub async fn new(config: Config) -> Result<Self> {
        let main = match &config.model {
            Some(spec) => Target::parse(spec)?,
            None => default_target(&config).await?,
        };
        Ok(Self {
            config,
            main,
            built: HashMap::new(),
            #[cfg(test)]
            usable: Vec::new(),
        })
    }

    pub fn main(&self) -> &Target {
        &self.main
    }

    pub fn set_main(&mut self, target: Target) {
        self.main = target;
        self.forget();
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
        let spec = match (self.config.roles.get(&role), &self.main) {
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
            .filter(|s| *s != current && s.contains('/'))?
            .clone();
        self.get(&spec).await.ok().map(|b| (spec, b))
    }

    /// Another provider that can run now, after those of the `tried` models stayed unavailable. Only a local
    /// model or a provider the user named in the config: a key lying around is not permission to spend on it.
    pub async fn fallback(&mut self, tried: &[String]) -> Option<(String, Arc<dyn ModelBackend>)> {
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
                && (backend.capabilities().local || names_provider(&self.config, &other))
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

async fn default_target(config: &Config) -> Result<Target> {
    if let Some(spec) = backends::model::preferred(config).await {
        return Ok(Target::Model(spec));
    }
    let deny = &config.permissions.deny;
    let usable = |a: &Arc<dyn AgentBackend>| a.available() && check_agent(a.id(), deny).is_ok();
    if let Some(agent) = backends::agents().into_iter().find(usable) {
        return Ok(Target::Agent(agent.id().into()));
    }
    // A key that may be there for another program: better than nothing.
    if let Some(spec) = backends::model::usable(config).await.into_iter().next() {
        return Ok(Target::Model(spec));
    }
    Err(Error::Credential(
        "nothing to run. Add a key with `varuna auth add <provider>`, start Ollama, or install and sign in to claude or codex"
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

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
