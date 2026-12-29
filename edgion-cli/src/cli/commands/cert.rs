use crate::cli::{client::EdgionClient, TargetType};
use anyhow::{ensure, Result};
use clap::{Args, Subcommand, ValueEnum};
use edgion_common::certificate_diagnostics::{CertificatePage, CertificateQuery, CertificateRole};
use std::io::{self, Write};
use tabled::{builder::Builder, settings::Style};

#[derive(Subcommand, Debug)]
pub enum CertificateCommand {
    /// List certificate observations across namespaces or in one namespace
    List(CertificateOptions),
    /// Show references to a Secret in one namespace (default: default)
    Get {
        /// Secret name
        name: String,
        #[command(flatten)]
        options: CertificateOptions,
    },
}

#[derive(Args, Debug)]
pub struct CertificateOptions {
    /// Filter by Secret namespace
    #[arg(short, long)]
    namespace: Option<String>,
    /// Maximum rows per page (1-50, default 20)
    #[arg(long)]
    limit: Option<usize>,
    /// Row offset (0-10000)
    #[arg(long)]
    offset: Option<usize>,
    /// Output format
    #[arg(short, long, value_enum, default_value = "table")]
    output: Format,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum Format {
    Table,
    Json,
    Yaml,
}

impl CertificateCommand {
    fn options(&self) -> &CertificateOptions {
        match self {
            Self::List(options) | Self::Get { options, .. } => options,
        }
    }

    pub(crate) fn query(&self) -> Result<CertificateQuery> {
        let options = self.options();
        let mut query = CertificateQuery {
            namespace: options.namespace.clone(),
            name: None,
            limit: options.limit,
            offset: options.offset,
        };
        if let Self::Get { name, .. } = self {
            query.namespace.get_or_insert_with(|| "default".to_owned());
            query.name = Some(name.clone());
        }
        ensure!(query.validate(), "invalid certificate name, namespace or pagination");
        Ok(query)
    }

    pub(crate) async fn execute(&self, client: &EdgionClient, query: CertificateQuery) -> Result<()> {
        let page = client.certificates(&query).await?;
        let expected = match client.target() {
            TargetType::Client => CertificateRole::Gateway,
            TargetType::Center | TargetType::Server => CertificateRole::Controller,
        };
        ensure!(
            page.role == expected,
            "certificate endpoint role does not match the selected target"
        );
        ensure!(
            page.items.len() <= query.limit()
                && page.items.iter().all(|row| query.matches(&row.namespace, &row.name))
                && page
                    .next_offset
                    .is_none_or(|next| next > query.offset() && next == query.offset() + page.items.len()),
            "unexpected certificate page"
        );
        let output = match self.options().output {
            Format::Json => serde_json::to_string_pretty(&page)?,
            Format::Yaml => serde_saphyr::to_string(&page)?,
            Format::Table => table(&page),
        };
        let mut stdout = io::stdout().lock();
        match writeln!(stdout, "{}", output.trim_end()).and_then(|_| stdout.flush()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => Ok(result?),
        }
    }
}

fn table(page: &CertificatePage) -> String {
    let mut builder = Builder::default();
    builder.push_record([
        "SECRET",
        "RESOURCE VERSION",
        "SOURCE",
        "OWNER",
        "LISTENER",
        "INDEX",
        "STATE",
        "SERIAL",
        "EXPIRES",
        "VALIDITY",
        "REASONS",
    ]);
    for row in &page.items {
        let cert = row.certificate.as_ref();
        let cells = [
            format!("{}/{}", row.namespace, row.name),
            row.resource_version.as_deref().unwrap_or("-").to_owned(),
            row.source.clone(),
            row.owner.as_deref().unwrap_or("-").to_owned(),
            row.listener.as_deref().unwrap_or("-").to_owned(),
            row.reference_index.map_or_else(|| "-".to_owned(), |i| i.to_string()),
            if row.last_update_rejected && row.state != "Rejected" {
                format!("{} (update rejected)", row.state)
            } else {
                row.state.clone()
            },
            cert.map_or("-", |c| &c.serial_number).to_owned(),
            cert.map_or("-", |c| &c.not_after).to_owned(),
            cert.map_or("-", |c| &c.time_status).to_owned(),
            row.reasons.join(","),
        ];
        // Keep terminal output single-line and bound the padding of other rows.
        builder.push_record(cells.map(|value| {
            let mut chars = value.chars().map(|c| if c.is_control() { '?' } else { c });
            let mut cell = chars.by_ref().take(384).collect::<String>();
            if chars.next().is_some() {
                cell.push_str("...");
            }
            cell
        }));
    }
    let mut output = builder.build().with(Style::modern()).to_string();
    if let Some(next) = page.next_offset {
        output.push_str(&format!("\nNext page: --offset {next}"));
    }
    output
}
