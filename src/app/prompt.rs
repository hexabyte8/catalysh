// src/app/prompt.rs
// REPL prompt: `user@host> ` for the configured Catalyst Center.

use std::borrow::Cow;
use std::fs;

use clap_repl::reedline::{Prompt, PromptEditMode, PromptHistorySearch};

use super::config::{Config, get_config_path};

/// `user@host` from a config, where host is the Catalyst Center hostname or IP.
pub fn label(config: &Config) -> String {
    let url = config.dnac_url.trim();
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| {
            let rest = url.split_once("://").map_or(url, |(_, r)| r);
            rest.split(['/', ':'])
                .next()
                .unwrap_or_default()
                .to_string()
        });
    match (config.username.trim(), host.as_str()) {
        ("", "") => "catalysh".into(),
        ("", host) => host.into(),
        (user, "") => user.into(),
        (user, host) => format!("{user}@{host}"),
    }
}

/// Reads the saved config on each render, so `config` changes show immediately; never
/// starts setup.
pub struct ReplPrompt;

impl Prompt for ReplPrompt {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        fs::read_to_string(get_config_path())
            .ok()
            .and_then(|text| serde_yaml::from_str::<Config>(&text).ok())
            .map_or_else(|| "catalysh".into(), |config| label(&config).into())
    }

    fn render_prompt_right(&self) -> Cow<'_, str> {
        Cow::Borrowed("")
    }

    fn render_prompt_indicator(&self, _mode: PromptEditMode) -> Cow<'_, str> {
        Cow::Borrowed("> ")
    }

    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        Cow::Borrowed("::: ")
    }

    fn render_prompt_history_search_indicator(
        &self,
        history_search: PromptHistorySearch,
    ) -> Cow<'_, str> {
        Cow::Owned(format!("(search: {}) ", history_search.term))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(url: &str, user: &str) -> Config {
        serde_yaml::from_str(&format!(
            "dnac_url: \"{url}\"\nusername: \"{user}\"\nverify_ssl: true\n"
        ))
        .unwrap()
    }

    #[test]
    fn shows_user_at_controller_host() {
        assert_eq!(
            label(&config("https://catalyst-center.example.com", "admin")),
            "admin@catalyst-center.example.com"
        );
        assert_eq!(
            label(&config("https://10.1.2.3:8443/", "ops")),
            "ops@10.1.2.3"
        );
        assert_eq!(label(&config("dnac.corp", "ops")), "ops@dnac.corp");
        assert_eq!(label(&config("", "")), "catalysh");
    }
}
