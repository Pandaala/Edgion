pub mod auto_auth;
pub mod client;
pub mod commands;
pub mod output;
pub mod token;

use anyhow::Result;
use clap::builder::{OsStringValueParser, TypedValueParser};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::{self, Write};
use std::path::PathBuf;

use client::{EdgionClient, ServerTrust};
use output::OutputFormat;

/// Configuration view selected by the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum TargetType {
    /// Controller source configuration (read/write, port 12101)
    #[default]
    Center,
    /// Controller published cache (read-only, port 12101)
    Server,
    /// Gateway instance cache (read-only, port 12001)
    Client,
}

impl std::fmt::Display for TargetType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TargetType::Center => write!(f, "center"),
            TargetType::Server => write!(f, "server"),
            TargetType::Client => write!(f, "client"),
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "edgion-cli")]
#[command(about = "Edgion control tool for managing gateway resources", long_about = None)]
#[command(version)]
pub struct Cli {
    /// Select the configuration view
    /// center  Controller source configuration
    /// server  Controller published cache
    /// client  Gateway instance cache
    #[arg(
        long,
        short = 't',
        value_enum,
        default_value = "center",
        verbatim_doc_comment,
        long_help = "Select the configuration view"
    )]
    pub target: TargetType,

    /// Override the target's default address (e.g., http://localhost:12101)
    #[arg(long)]
    pub server: Option<String>,

    /// Unix socket path (e.g., /var/run/edgion/edgion.sock)
    #[arg(long)]
    pub socket: Option<PathBuf>,

    /// Pre-shared bearer token to use as `Authorization: Bearer <token>`.
    /// Takes precedence over the `EDGION_TOKEN` environment variable and the
    /// cached token in `~/.edgion/token`.  When resolved, `ensure_auth`
    /// (the `/auth/status` pre-flight check) is skipped entirely; the first
    /// real request performs lazy validation (401 = unknown token, 403 = denied).
    /// Gateway cert queries use --token or EDGION_GATEWAY_ADMIN_TOKEN only.
    /// NOTE: `-t` is taken by `--target`; this flag is long-only.
    #[arg(long, value_name = "TOKEN")]
    pub token: Option<String>,

    /// PEM file of CA certificates that verify an `https://` server (and an
    /// `https://` proxy). It replaces the OS CA bundle (use it for a private CA).
    /// An empty value means unset. Commands that do not contact the Edgion server
    /// never read it.
    #[arg(
        long,
        value_name = "PATH",
        env = "EDGION_CA_CERT",
        value_parser = OsStringValueParser::new().map(PathBuf::from)
    )]
    pub ca_cert: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Inspect downstream certificates in the Controller runtime or a Gateway instance
    #[command(subcommand)]
    Cert(commands::cert::CertificateCommand),

    /// Apply a configuration from a file or directory
    Apply {
        /// File or directory path; repeat the flag to reuse one client for an ordered batch
        #[arg(short, long, required = true, action = clap::ArgAction::Append)]
        file: Vec<String>,

        /// Validate each document with the Controller without applying changes
        #[arg(long, default_value = "false")]
        dry_run: bool,
    },

    /// Compare local manifests with the Controller's persisted source objects
    Diff {
        /// Manifest file in YAML or JSON; repeat for multiple files
        #[arg(short, long, required = true, action = clap::ArgAction::Append)]
        file: Vec<PathBuf>,
    },

    /// Get resources
    Get {
        /// Resource kind (e.g., httproute, service, gateway)
        kind: String,

        /// Resource name (optional, lists all if not specified)
        name: Option<String>,

        /// Namespace
        #[arg(short, long)]
        namespace: Option<String>,

        /// Output format: table, json, yaml, wide
        #[arg(short, long, default_value = "table")]
        output: String,

        /// Use the metadata-only `/api/v1/keys/...` endpoint (debug / AI-diagnostic
        /// use case). Only valid with `--target center` (default).
        #[arg(long)]
        metadata_only: bool,

        /// Source API page size: default 10, maximum 100. Use --all to follow
        /// continuation tokens. Processed diagnostic targets retain their own contract.
        #[arg(long)]
        limit: Option<u32>,

        /// Continue token from a previous response, to fetch the next page.
        /// Mutually exclusive with `--all`.
        #[arg(long = "continue")]
        continue_token: Option<String>,

        /// Auto-paginate: loop until `continue_token` is null, output items
        /// concatenated as a JSON array / YAML sequence (envelope stripped).
        #[arg(long, conflicts_with = "continue_token")]
        all: bool,
    },

    /// Read Controller instance information and readiness as JSON
    ServerInfo,

    /// Read per-parent Route conditions from the Controller's published cache (requires -t server)
    RouteStatus(commands::route_status::RouteStatusArgs),

    /// Inspect cache publication on explicitly selected Gateway instances (JSON)
    FleetSyncStatus(commands::fleet_sync_status::FleetArgs),

    /// Read a Controller diagnostics report as JSON
    Diagnostics {
        #[command(subcommand)]
        report: DiagnosticReport,
    },

    /// Delete a resource
    Delete {
        /// Resource kind (required if not using --file)
        kind: Option<String>,

        /// Resource name (required if not using --file)
        name: Option<String>,

        /// Namespace
        #[arg(short, long)]
        namespace: Option<String>,

        /// Delete resource specified in file
        #[arg(short, long)]
        file: Option<String>,
    },

    /// Generate mTLS certificates for conf_sync gRPC channel
    GenCerts(commands::gen_certs::GenCertsArgs),

    /// Persist a pre-shared bearer token locally (~/.edgion/token).
    ///
    /// Authentication is token-only — this does not contact a login endpoint with
    /// credentials. It saves the supplied token so later invocations pick it up
    /// automatically (lowest precedence, below `--token` and `EDGION_TOKEN`).
    Login {
        /// Pre-shared bearer token to persist (the exact `Authorization: Bearer`
        /// value; pair it with the controller `cli_tokens[].token_sha256`).
        #[arg(long, value_name = "TOKEN")]
        token: String,
    },

    /// Generate a new CLI token (32 CSPRNG bytes, URL-safe base64, `edg_` prefix).
    ///
    /// Prints the token (use with `--token` / `EDGION_TOKEN`) and the SHA-256 hex
    /// digest to paste into the controller `cli_tokens[].token_sha256`.
    /// The full `edg_`-prefixed token is hashed — the exact string sent as Bearer.
    /// Does not contact the controller.
    GenToken,

    /// Inspect or convert Proxy-Wasm artifacts locally (no authentication or network).
    Wasm(commands::wasm::WasmArgs),

    /// Inspect inline WAF rules locally (no authentication or network).
    Waf(commands::waf::WafArgs),
}

#[derive(Subcommand, Debug, Clone, Copy)]
pub enum DiagnosticReport {
    /// List configuration files defining the same resource
    Conflicts,
    /// List resources containing unrecognized configuration fields
    UnknownFields,
}

impl DiagnosticReport {
    fn matches_data(self, data: &serde_json::Value) -> bool {
        use serde_json::Value;

        fn string_list(value: &Value) -> bool {
            value.as_array().is_some_and(|items| items.iter().all(Value::is_string))
        }

        match self {
            Self::Conflicts => data["conflicts"].as_array().is_some_and(|items| {
                items.iter().all(|item| {
                    item["kind"].is_string()
                        && item["key"].is_string()
                        && item["winner"].is_string()
                        && string_list(&item["losers"])
                })
            }),
            Self::UnknownFields => {
                data["total"].is_u64()
                    && data["truncated"].is_boolean()
                    && data["items"].as_array().is_some_and(|items| {
                        items.iter().all(|item| {
                            item["kind"].is_string()
                                && item["namespace"].is_string()
                                && item["name"].is_string()
                                && string_list(&item["paths"])
                        })
                    })
            }
        }
    }
}

impl Cli {
    pub async fn run(&self) -> Result<()> {
        // GenCerts does not need an EdgionClient connection
        if let Commands::GenCerts(args) = &self.command {
            return commands::gen_certs::execute(args).await;
        }

        // Login does not need an EdgionClient; it only persists a token (with an
        // optional best-effort /auth/status probe).
        if let Commands::Login { token } = &self.command {
            let base_url = self.server.clone().unwrap_or_else(|| {
                format!(
                    "http://localhost:{}",
                    match self.target {
                        TargetType::Center | TargetType::Server => 12101,
                        TargetType::Client => 12001,
                    }
                )
            });
            return commands::login::login(&base_url, token, self.ca_cert.as_deref()).await;
        }

        // GenToken does not contact the controller at all — short-circuit before auth
        if let Commands::GenToken = &self.command {
            return token::gen_token();
        }

        // Wasm tooling is deliberately local-only. Keep this short-circuit before
        // token resolution and EdgionClient construction so even an invalid
        // server/token environment cannot cause authentication or network work.
        if let Commands::Wasm(args) = &self.command {
            return commands::wasm::execute(args);
        }
        if let Commands::Waf(args) = &self.command {
            return commands::waf::execute(args);
        }

        // Pre-flight compat check: --metadata-only only works with --target center.
        // Must fire before ensure_auth so the error is immediate (no network call
        // needed to diagnose an invalid flag combination).
        if let Commands::Get {
            metadata_only: true, ..
        } = &self.command
        {
            if self.target != TargetType::Center {
                eprintln!(
                    "Error: --metadata-only only works with --target center (got {:?}).",
                    self.target
                );
                std::process::exit(2);
            }
        }

        if matches!(self.command, Commands::Diagnostics { .. }) && self.target != TargetType::Center {
            anyhow::bail!("diagnostics requires --target center");
        }
        if matches!(self.command, Commands::ServerInfo) && self.target != TargetType::Center {
            anyhow::bail!("server-info requires --target center");
        }
        if let Commands::FleetSyncStatus(args) = &self.command {
            anyhow::ensure!(
                self.target == TargetType::Center,
                "fleet-sync-status requires --target center"
            );
            anyhow::ensure!(self.socket.is_none(), "fleet-sync-status requires HTTP(S) origins");
            let peers = args.peers(self.server.as_deref())?;
            let controller = self.authenticated_client(true, &peers).await?;
            return args.inspect(&controller, peers).await;
        }

        let diff = matches!(self.command, Commands::Diff { .. });
        if diff && self.target != TargetType::Center {
            anyhow::bail!("diff requires --target center");
        }
        let route_status = matches!(self.command, Commands::RouteStatus(_));
        if route_status && self.target != TargetType::Server {
            anyhow::bail!("route-status requires --target server");
        }
        if let Commands::Cert(command) = &self.command {
            let query = command.query()?;
            let client = self.authenticated_client(true, &[]).await?;
            return command.execute(&client, query).await;
        }
        let client = self.authenticated_client(diff || route_status, &[]).await?;
        self.dispatch(client).await
    }

    async fn authenticated_client(
        &self,
        restrict_diagnostics: bool,
        gateway_origins: &[String],
    ) -> Result<EdgionClient> {
        let setup_error = |error, message| {
            if restrict_diagnostics {
                anyhow::Error::msg(message)
            } else {
                error
            }
        };
        // Resolve the bearer token (token-only auth):
        //   --token flag > EDGION_TOKEN env var > ~/.edgion/token file.
        // When a token is resolved we inject it as a static Bearer and skip
        // ensure_auth entirely. Lazy validation: the first real request returns
        // 401 (unknown token) or 403 (denied).
        let cli_token = if self.target == TargetType::Client && matches!(self.command, Commands::Cert(_)) {
            Some(auto_auth::gateway_token(self.token.as_deref())?)
        } else {
            auto_auth::resolve_token(self.token.as_deref())
        };
        let trust = ServerTrust::from_ca_cert(self.ca_cert.as_deref())
            .map_err(|e| setup_error(e, "could not configure admin API trust"))?;
        let mut server = self.server.clone();
        if restrict_diagnostics {
            anyhow::ensure!(self.socket.is_none(), "command requires an HTTP(S) admin endpoint");
            if let Some(base) = &mut server {
                let url = url::Url::parse(base).map_err(|_| anyhow::anyhow!("invalid admin endpoint"))?;
                anyhow::ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none(),
                    "invalid admin endpoint"
                );
                *base = url.as_str().trim_end_matches('/').to_owned();
            }
        }

        let needs_auth_probe = cli_token.is_none();
        let mut client = EdgionClient::for_endpoints(self.target, server, &trust, cli_token, gateway_origins)
            .map_err(|e| setup_error(e, "could not configure admin API connection"))?;
        if needs_auth_probe {
            client.ensure_auth().await.map_err(|error| {
                if restrict_diagnostics && !error.is::<client::AuthProbeError>() {
                    anyhow::anyhow!("Controller authentication connection failed")
                } else {
                    error
                }
            })?;
        }
        Ok(client)
    }

    /// Dispatch the subcommand after the client is authenticated.
    async fn dispatch(&self, client: EdgionClient) -> Result<()> {
        match &self.command {
            Commands::Diff { file } => commands::diff::execute(&client, file).await,
            Commands::ServerInfo => print_report(&client.server_info().await?),
            Commands::RouteStatus(args) => print_report(&args.report(&client).await?),
            Commands::Diagnostics { report } => print_report(&client.diagnostics(*report).await?),
            Commands::Apply { file, dry_run } => {
                if self.target != TargetType::Center {
                    anyhow::bail!("apply command only supported for 'center' target");
                }
                commands::apply::apply_many(&client, file, *dry_run).await
            }
            Commands::Get {
                kind,
                name,
                namespace,
                output,
                metadata_only,
                limit,
                continue_token,
                all,
            } => {
                let format = OutputFormat::parse(output)?;
                commands::get::get(
                    &client,
                    kind,
                    name.as_deref(),
                    namespace.as_deref(),
                    format,
                    commands::get::GetOptions {
                        metadata_only: *metadata_only,
                        limit: *limit,
                        continue_token: continue_token.clone(),
                        all: *all,
                    },
                )
                .await
            }
            Commands::Delete {
                kind,
                name,
                namespace,
                file,
            } => {
                if self.target != TargetType::Center {
                    anyhow::bail!("delete command only supported for 'center' target");
                }
                commands::delete::delete(
                    &client,
                    kind.as_deref(),
                    name.as_deref(),
                    namespace.as_deref(),
                    file.as_deref(),
                )
                .await
            }
            Commands::GenCerts(_)
            | Commands::Cert(_)
            | Commands::FleetSyncStatus(_)
            | Commands::Login { .. }
            | Commands::GenToken
            | Commands::Wasm(_)
            | Commands::Waf(_) => {
                unreachable!() // all handled before dispatch
            }
        }
    }
}

fn print_report(report: &serde_json::Value) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let written = serde_json::to_writer_pretty(&mut stdout, report)
        .map_err(io::Error::from)
        .and_then(|()| stdout.write_all(b"\n"))
        .and_then(|()| stdout.flush());
    match written {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cli/mod_test/cli_token_precedence_tests.rs"]
mod cli_token_precedence_tests;

#[cfg(test)]
#[path = "../../tests/unit/cli/mod_test/target_help_tests.rs"]
mod target_help_tests;
