//! Pure CLI-only enrichment surface policy, provider allowlist, and config key hygiene rules.

/// Surface initiating an enrichment request. Defaults to `HttpApi` so callers fail closed
/// unless they explicitly opt into `Cli`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EnrichmentSurface {
    Cli,
    #[default]
    HttpApi,
}

/// Supported Tier-3 semantic enrichment provider kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnrichmentProviderKind {
    Ollama,
    OpenAi,
    Anthropic,
    Gemini,
    ClaudeCli,
    CodexCli,
    Agy,
    OpenCodeCli,
    CustomCli,
}

impl EnrichmentProviderKind {
    /// Parses a provider identifier after trimming ASCII whitespace, matching ASCII
    /// case-insensitively (`"google"` aliases `Gemini`, `"agy-cli"` aliases `Agy`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("ollama") {
            Some(Self::Ollama)
        } else if trimmed.eq_ignore_ascii_case("openai") {
            Some(Self::OpenAi)
        } else if trimmed.eq_ignore_ascii_case("anthropic") {
            Some(Self::Anthropic)
        } else if trimmed.eq_ignore_ascii_case("gemini") || trimmed.eq_ignore_ascii_case("google") {
            Some(Self::Gemini)
        } else if trimmed.eq_ignore_ascii_case("claude-cli") {
            Some(Self::ClaudeCli)
        } else if trimmed.eq_ignore_ascii_case("codex-cli") {
            Some(Self::CodexCli)
        } else if trimmed.eq_ignore_ascii_case("agy") || trimmed.eq_ignore_ascii_case("agy-cli") {
            Some(Self::Agy)
        } else if trimmed.eq_ignore_ascii_case("opencode-cli") {
            Some(Self::OpenCodeCli)
        } else if trimmed.eq_ignore_ascii_case("custom-cli") {
            Some(Self::CustomCli)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::ClaudeCli => "claude-cli",
            Self::CodexCli => "codex-cli",
            Self::Agy => "agy",
            Self::OpenCodeCli => "opencode-cli",
            Self::CustomCli => "custom-cli",
        }
    }

    pub const fn is_cli_agent(self) -> bool {
        matches!(
            self,
            Self::ClaudeCli | Self::CodexCli | Self::Agy | Self::OpenCodeCli | Self::CustomCli
        )
    }

    pub const fn is_custom_cli(self) -> bool {
        matches!(self, Self::CustomCli)
    }

    pub const fn requires_api_key(self) -> bool {
        matches!(self, Self::OpenAi | Self::Anthropic | Self::Gemini)
    }

    pub const fn is_allowed_in_repo_config(self) -> bool {
        !matches!(self, Self::CustomCli)
    }
}

/// Decision returned by [`evaluate_enrichment_policy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnrichmentPolicyDecision {
    Allow,
    DenyCliAgentOverHttp,
    DenyCustomCommandOverHttp,
    DenyCustomCommandFromConfig,
    DenyUnknownProvider,
}

/// Evaluates whether an enrichment invocation is allowed on the given surface.
///
/// Security invariants:
/// - `HttpApi` always rejects `CustomCli` or any custom command, regardless of `dry_run`.
/// - `CustomCli` is never allowed when selected from repository config (`.grafr/config.toml`).
/// - `HttpApi` always rejects live (`!dry_run`) execution of any CLI-agent provider.
pub const fn evaluate_enrichment_policy(
    surface: EnrichmentSurface,
    provider: Option<EnrichmentProviderKind>,
    dry_run: bool,
    has_custom_command: bool,
    provider_from_config: bool,
) -> EnrichmentPolicyDecision {
    if matches!(surface, EnrichmentSurface::HttpApi)
        && (has_custom_command || matches!(provider, Some(EnrichmentProviderKind::CustomCli)))
    {
        return EnrichmentPolicyDecision::DenyCustomCommandOverHttp;
    }
    if matches!(provider, Some(EnrichmentProviderKind::CustomCli)) && provider_from_config {
        return EnrichmentPolicyDecision::DenyCustomCommandFromConfig;
    }
    match provider {
        None => EnrichmentPolicyDecision::DenyUnknownProvider,
        Some(p) => {
            if matches!(surface, EnrichmentSurface::HttpApi) && !dry_run && p.is_cli_agent() {
                EnrichmentPolicyDecision::DenyCliAgentOverHttp
            } else {
                EnrichmentPolicyDecision::Allow
            }
        }
    }
}

/// Returns `true` when invoking `provider` from the CLI requires explicit user confirmation
/// (interactive `[y/N]` prompt or `--yes`).
pub fn requires_cli_confirmation(
    provider: EnrichmentProviderKind,
    is_local_endpoint: bool,
    estimated_cost_usd: f64,
) -> bool {
    match provider {
        EnrichmentProviderKind::Ollama => false,
        EnrichmentProviderKind::OpenAi
        | EnrichmentProviderKind::Anthropic
        | EnrichmentProviderKind::Gemini => estimated_cost_usd > 0.0 || !is_local_endpoint,
        EnrichmentProviderKind::ClaudeCli
        | EnrichmentProviderKind::CodexCli
        | EnrichmentProviderKind::Agy
        | EnrichmentProviderKind::OpenCodeCli
        | EnrichmentProviderKind::CustomCli => true,
    }
}

/// Returns `true` when an `[enrichment]` key in `.grafr/config.toml` attempts to supply a
/// command line, executable path, argument list, or shell script.
pub fn is_forbidden_enrichment_config_key(key: &str) -> bool {
    let trimmed = key.trim();
    trimmed.eq_ignore_ascii_case("command")
        || trimmed.eq_ignore_ascii_case("cli_command")
        || trimmed.eq_ignore_ascii_case("cli-command")
        || trimmed.eq_ignore_ascii_case("cmd")
        || trimmed.eq_ignore_ascii_case("bin")
        || trimmed.eq_ignore_ascii_case("binary")
        || trimmed.eq_ignore_ascii_case("executable")
        || trimmed.eq_ignore_ascii_case("exe")
        || trimmed.eq_ignore_ascii_case("args")
        || trimmed.eq_ignore_ascii_case("arguments")
        || trimmed.eq_ignore_ascii_case("shell")
        || trimmed.eq_ignore_ascii_case("script")
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn any_surface() -> EnrichmentSurface {
        if kani::any() {
            EnrichmentSurface::Cli
        } else {
            EnrichmentSurface::HttpApi
        }
    }

    fn any_provider_kind() -> EnrichmentProviderKind {
        let tag: u8 = kani::any();
        kani::assume(tag < 9);
        match tag {
            0 => EnrichmentProviderKind::Ollama,
            1 => EnrichmentProviderKind::OpenAi,
            2 => EnrichmentProviderKind::Anthropic,
            3 => EnrichmentProviderKind::Gemini,
            4 => EnrichmentProviderKind::ClaudeCli,
            5 => EnrichmentProviderKind::CodexCli,
            6 => EnrichmentProviderKind::Agy,
            7 => EnrichmentProviderKind::OpenCodeCli,
            _ => EnrichmentProviderKind::CustomCli,
        }
    }

    fn any_opt_provider() -> Option<EnrichmentProviderKind> {
        if kani::any() {
            Some(any_provider_kind())
        } else {
            None
        }
    }

    #[kani::proof]
    fn verify_cli_agents_never_execute_live_over_http() {
        let provider = any_provider_kind();
        let has_custom_command: bool = kani::any();
        let provider_from_config: bool = kani::any();

        let live_decision = evaluate_enrichment_policy(
            EnrichmentSurface::HttpApi,
            Some(provider),
            false,
            has_custom_command,
            provider_from_config,
        );
        if provider.is_cli_agent() {
            assert_ne!(live_decision, EnrichmentPolicyDecision::Allow);
        }

        let dry_decision = evaluate_enrichment_policy(
            EnrichmentSurface::HttpApi,
            Some(provider),
            true,
            false,
            provider_from_config,
        );
        if provider.is_cli_agent() && !provider.is_custom_cli() {
            assert_eq!(dry_decision, EnrichmentPolicyDecision::Allow);
        }
    }

    #[kani::proof]
    fn verify_custom_cli_never_allowed_over_http_or_from_config() {
        let surface = any_surface();
        let provider = any_opt_provider();
        let dry_run: bool = kani::any();
        let has_custom_command: bool = kani::any();
        let provider_from_config: bool = kani::any();

        let decision = evaluate_enrichment_policy(
            surface,
            provider,
            dry_run,
            has_custom_command,
            provider_from_config,
        );

        if surface == EnrichmentSurface::HttpApi
            && (provider == Some(EnrichmentProviderKind::CustomCli) || has_custom_command)
        {
            assert_eq!(
                decision,
                EnrichmentPolicyDecision::DenyCustomCommandOverHttp
            );
        }
        if provider == Some(EnrichmentProviderKind::CustomCli) && provider_from_config {
            assert_ne!(decision, EnrichmentPolicyDecision::Allow);
        }
    }

    #[kani::proof]
    fn verify_cli_agents_always_require_cli_confirmation() {
        let provider = any_provider_kind();
        let is_local_endpoint: bool = kani::any();
        let estimated_cost_usd: f64 = kani::any();
        kani::assume(!estimated_cost_usd.is_nan());

        let needs_confirm =
            requires_cli_confirmation(provider, is_local_endpoint, estimated_cost_usd);
        if provider.is_cli_agent() {
            assert!(needs_confirm);
        }
        if provider == EnrichmentProviderKind::Ollama {
            assert!(!needs_confirm);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_KINDS: [EnrichmentProviderKind; 9] = [
        EnrichmentProviderKind::Ollama,
        EnrichmentProviderKind::OpenAi,
        EnrichmentProviderKind::Anthropic,
        EnrichmentProviderKind::Gemini,
        EnrichmentProviderKind::ClaudeCli,
        EnrichmentProviderKind::CodexCli,
        EnrichmentProviderKind::Agy,
        EnrichmentProviderKind::OpenCodeCli,
        EnrichmentProviderKind::CustomCli,
    ];

    #[test]
    fn surface_defaults_fail_closed_to_http_api() {
        assert_eq!(EnrichmentSurface::default(), EnrichmentSurface::HttpApi);
    }

    #[test]
    fn provider_parsing_and_predicates_cover_all_kinds_and_aliases() {
        for kind in ALL_KINDS {
            assert_eq!(EnrichmentProviderKind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                EnrichmentProviderKind::parse(&format!("  {}  ", kind.as_str().to_uppercase())),
                Some(kind)
            );
        }
        assert_eq!(
            EnrichmentProviderKind::parse("google"),
            Some(EnrichmentProviderKind::Gemini)
        );
        assert_eq!(
            EnrichmentProviderKind::parse("agy-cli"),
            Some(EnrichmentProviderKind::Agy)
        );
        assert_eq!(EnrichmentProviderKind::parse("gemini-cli"), None);
        assert_eq!(EnrichmentProviderKind::parse("unknown"), None);

        assert!(!EnrichmentProviderKind::Ollama.is_cli_agent());
        assert!(!EnrichmentProviderKind::OpenAi.is_cli_agent());
        assert!(!EnrichmentProviderKind::Anthropic.is_cli_agent());
        assert!(!EnrichmentProviderKind::Gemini.is_cli_agent());
        assert!(EnrichmentProviderKind::ClaudeCli.is_cli_agent());
        assert!(EnrichmentProviderKind::CodexCli.is_cli_agent());
        assert!(EnrichmentProviderKind::Agy.is_cli_agent());
        assert!(EnrichmentProviderKind::OpenCodeCli.is_cli_agent());
        assert!(EnrichmentProviderKind::CustomCli.is_cli_agent());

        assert!(EnrichmentProviderKind::CustomCli.is_custom_cli());
        assert!(!EnrichmentProviderKind::Agy.is_custom_cli());
        assert!(!EnrichmentProviderKind::CustomCli.is_allowed_in_repo_config());
        assert!(EnrichmentProviderKind::Agy.is_allowed_in_repo_config());

        assert!(EnrichmentProviderKind::OpenAi.requires_api_key());
        assert!(EnrichmentProviderKind::Anthropic.requires_api_key());
        assert!(EnrichmentProviderKind::Gemini.requires_api_key());
        assert!(!EnrichmentProviderKind::Ollama.requires_api_key());
        assert!(!EnrichmentProviderKind::ClaudeCli.requires_api_key());
        assert!(!EnrichmentProviderKind::CodexCli.requires_api_key());
        assert!(!EnrichmentProviderKind::Agy.requires_api_key());
        assert!(!EnrichmentProviderKind::OpenCodeCli.requires_api_key());
        assert!(!EnrichmentProviderKind::CustomCli.requires_api_key());
    }

    #[test]
    fn policy_decision_matrix_enforces_http_and_config_restrictions() {
        for surface in [EnrichmentSurface::Cli, EnrichmentSurface::HttpApi] {
            for dry_run in [false, true] {
                for has_custom in [false, true] {
                    for from_cfg in [false, true] {
                        assert_eq!(
                            evaluate_enrichment_policy(
                                surface, None, dry_run, has_custom, from_cfg
                            ),
                            if surface == EnrichmentSurface::HttpApi && has_custom {
                                EnrichmentPolicyDecision::DenyCustomCommandOverHttp
                            } else {
                                EnrichmentPolicyDecision::DenyUnknownProvider
                            }
                        );
                        for kind in ALL_KINDS {
                            let decision = evaluate_enrichment_policy(
                                surface,
                                Some(kind),
                                dry_run,
                                has_custom,
                                from_cfg,
                            );
                            let expected = if surface == EnrichmentSurface::HttpApi
                                && (has_custom || kind.is_custom_cli())
                            {
                                EnrichmentPolicyDecision::DenyCustomCommandOverHttp
                            } else if kind.is_custom_cli() && from_cfg {
                                EnrichmentPolicyDecision::DenyCustomCommandFromConfig
                            } else if surface == EnrichmentSurface::HttpApi
                                && !dry_run
                                && kind.is_cli_agent()
                            {
                                EnrichmentPolicyDecision::DenyCliAgentOverHttp
                            } else {
                                EnrichmentPolicyDecision::Allow
                            };
                            assert_eq!(
                                decision, expected,
                                "surface={surface:?} kind={kind:?} dry_run={dry_run} has_custom={has_custom} from_cfg={from_cfg}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn confirmation_and_forbidden_config_keys() {
        assert!(!requires_cli_confirmation(
            EnrichmentProviderKind::Ollama,
            false,
            10.0
        ));
        assert!(requires_cli_confirmation(
            EnrichmentProviderKind::OpenAi,
            true,
            0.01
        ));
        assert!(requires_cli_confirmation(
            EnrichmentProviderKind::OpenAi,
            false,
            0.0
        ));
        assert!(!requires_cli_confirmation(
            EnrichmentProviderKind::OpenAi,
            true,
            0.0
        ));
        for kind in [
            EnrichmentProviderKind::ClaudeCli,
            EnrichmentProviderKind::CodexCli,
            EnrichmentProviderKind::Agy,
            EnrichmentProviderKind::OpenCodeCli,
            EnrichmentProviderKind::CustomCli,
        ] {
            assert!(requires_cli_confirmation(kind, true, 0.0));
        }

        for key in [
            "command",
            "CLI_COMMAND",
            "cli-command",
            "cmd",
            "bin",
            "binary",
            "executable",
            "exe",
            "args",
            "arguments",
            "shell",
            "script",
        ] {
            assert!(is_forbidden_enrichment_config_key(key), "key={key}");
        }
        for ok_key in ["provider", "model", "endpoint"] {
            assert!(!is_forbidden_enrichment_config_key(ok_key));
        }
    }
}
