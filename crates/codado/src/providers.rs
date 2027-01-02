//! `codado providers`: list, add (from a preset or a URL), edit, remove and test model providers
//! through the daemon (which starts when needed). Keys are typed without echo or read from stdin,
//! and only ever travel to the daemon, which keeps them in its `.env`.

use crate::cli::{ProviderAddArgs, ProviderEditArgs, ProvidersCmd};
use crate::fmt;
use anyhow::Context;
use codado_client::{Client, ConnectOptions};
use codado_core::protocol::{ProviderEdit, ProviderPreset};
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

async fn connect() -> anyhow::Result<Client> {
    let exe = std::env::current_exe().context("cannot locate the codado executable")?;
    let (client, _events) = Client::connect(ConnectOptions {
        client_name: "codado-providers".into(),
        spawn_exe: Some(exe),
        auto_reconnect: false,
        ..ConnectOptions::default()
    })
    .await
    .context("connecting to the codado daemon")?;
    Ok(client)
}

pub async fn run(cmd: Option<ProvidersCmd>) -> anyhow::Result<ExitCode> {
    let client = connect().await?;
    match cmd.unwrap_or(ProvidersCmd::List) {
        ProvidersCmd::List => list(&client).await,
        ProvidersCmd::Presets => presets(&client).await,
        ProvidersCmd::Add(args) => add(&client, args).await,
        ProvidersCmd::Edit(args) => edit(&client, args).await,
        ProvidersCmd::Remove { id } => {
            client.remove_provider(&id).await.with_context(|| format!("removing provider {}", fmt::sanitize_line(&id)))?;
            println!("removed provider {}", fmt::sanitize_line(&id));
            Ok(ExitCode::SUCCESS)
        }
        ProvidersCmd::Test { id } => {
            let r = client.test_provider(&id).await.with_context(|| format!("testing provider {}", fmt::sanitize_line(&id)))?;
            Ok(report_test(&id, r.ok, r.latency_ms, r.models, r.error.as_deref()))
        }
    }
}

async fn list(client: &Client) -> anyhow::Result<ExitCode> {
    let config = client.get_config().await.context("reading the configuration")?;
    let statuses = client.list_providers().await.context("listing providers")?;
    let default = config.default_model.provider.clone();
    let mut rows = vec![["PROVIDER".to_owned(), "KIND".to_owned(), "KEY".to_owned(), "STATUS".to_owned(), "MODELS".to_owned(), "ADDRESS".to_owned()]];
    for (id, p) in &config.providers {
        let st = statuses.iter().find(|s| &s.id == id);
        let kind = p.preset.clone().unwrap_or_else(|| serde_json::to_value(p.profile).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default());
        let key = match (&p.api_key_hint, p.has_api_key) {
            (Some(h), _) => h.clone(),
            (None, true) => "set".to_owned(),
            (None, false) => "-".to_owned(),
        };
        let status = match st.and_then(|s| s.connected) {
            Some(true) => "ok".to_owned(),
            Some(false) => st.and_then(|s| s.last_error.as_ref()).map(|e| fmt::one_line(&e.message, 40)).unwrap_or_else(|| "error".to_owned()),
            None => "-".to_owned(),
        };
        let name = if *id == default { format!("{id} (default)") } else { id.clone() };
        rows.push([name, kind, key, status, st.map(|s| s.models.to_string()).unwrap_or_default(), p.base_url.clone()]);
    }
    print_table(&rows);
    println!("\nAdd one with `codado providers add <preset>` (see `codado providers presets`); change one with `codado providers edit <name>`.");
    Ok(ExitCode::SUCCESS)
}

async fn presets(client: &Client) -> anyhow::Result<ExitCode> {
    let presets = client.list_provider_presets().await.context("listing presets")?;
    let mut rows = vec![["PRESET".to_owned(), "NAME".to_owned(), "KEY".to_owned(), "ADDRESS".to_owned()]];
    for p in &presets {
        let key = if p.local { "local, none".to_owned() } else { p.api_key_env.clone().unwrap_or_else(|| "required".to_owned()) };
        rows.push([p.id.clone(), p.name.clone(), key, p.base_url.clone()]);
    }
    print_table(&rows);
    println!("\n`codado providers add <preset>` asks for the key; a key already in its variable is used as is.");
    println!("Any other OpenAI-compatible server: `codado providers add <name> --url https://host/v1`.");
    Ok(ExitCode::SUCCESS)
}

async fn add(client: &Client, args: ProviderAddArgs) -> anyhow::Result<ExitCode> {
    let presets = client.list_provider_presets().await.context("listing presets")?;
    let preset: Option<&ProviderPreset> = presets.iter().find(|p| p.id == args.name);
    if preset.is_none() && args.url.is_none() {
        anyhow::bail!(
            "`{}` is not a preset (see `codado providers presets`); for another server pass its address with --url",
            fmt::sanitize_line(&args.name)
        );
    }
    let id = args.id.clone().unwrap_or_else(|| args.name.clone());
    let key = if args.no_key {
        None
    } else if args.key_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).context("reading the key from stdin")?;
        Some(line.trim().to_owned()).filter(|k| !k.is_empty())
    } else if std::io::stdin().is_terminal() && preset.is_none_or(|p| !p.local) {
        let label = preset.map_or_else(|| id.clone(), |p| p.name.clone());
        let mut prompt = format!("API key for {label}");
        if let Some(url) = preset.and_then(|p| p.key_url.as_deref()) {
            prompt.push_str(&format!(" (create one at {url})"));
        }
        // The preset's variable is offered only for the preset's own address: the key in it was
        // made for that service, and the daemon never sends it anywhere else either.
        let own_address = preset.is_some_and(|p| args.url.as_deref().is_none_or(|u| u.trim().trim_end_matches('/') == p.base_url));
        let var = preset.and_then(|p| p.api_key_env.as_deref()).filter(|_| own_address);
        match var {
            Some(var) => prompt.push_str(&format!("; leave empty to use ${var}: ")),
            None => prompt.push_str("; leave empty for none: "),
        }
        match (read_hidden(&prompt)?, var) {
            (Some(typed), _) => Some(typed),
            // The daemon may have started before the variable was exported, or from another
            // shell: its environment is not this terminal's. The value here is sent like a typed
            // key (it reaches only the daemon); only the variable's name is printed.
            (None, Some(var)) => match std::env::var(var).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
                Some(value) => {
                    eprintln!("using the key in ${var}");
                    Some(value)
                }
                None => None,
            },
            (None, None) => None,
        }
    } else {
        None
    };
    let r = client
        .add_provider(&id, preset.map(|p| p.id.as_str()), args.url.as_deref(), key.as_deref(), args.force)
        .await
        .with_context(|| format!("adding provider {}", fmt::sanitize_line(&id)))?;
    if r.added {
        let models = r.test.models.map(|n| format!("{n} models")).unwrap_or_else(|| "no model list".to_owned());
        if r.test.ok {
            println!("added provider {} ({models}); pick a model with `/model` in the TUI or the model picker in the app", fmt::sanitize_line(&id));
        } else {
            println!(
                "added provider {} although the test failed: {}",
                fmt::sanitize_line(&id),
                fmt::sanitize_line(r.test.error.as_deref().unwrap_or("unknown error"))
            );
        }
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!(
            "not added: {}\ncheck the address and the key, or pass --force to save it anyway",
            fmt::sanitize_line(r.test.error.as_deref().unwrap_or("the connection test failed"))
        );
        Ok(ExitCode::FAILURE)
    }
}

/// The [`ProviderEdit`] of `codado providers edit`; a header given by name alone is asked for
/// without echo.
fn provider_edit(args: &ProviderEditArgs) -> anyhow::Result<ProviderEdit> {
    let mut headers = BTreeMap::new();
    for h in &args.headers {
        match h.split_once('=') {
            Some((name, value)) => headers.insert(name.trim().to_owned(), Some(value.to_owned())),
            None => {
                let value = read_hidden(&format!("value of the {} header: ", fmt::sanitize_line(h.trim())))?
                    .ok_or_else(|| anyhow::anyhow!("no value for the {} header", fmt::sanitize_line(h.trim())))?;
                headers.insert(h.trim().to_owned(), Some(value))
            }
        };
    }
    for name in &args.remove_headers {
        headers.insert(name.trim().to_owned(), None);
    }
    let flag = |on: bool, off: bool| if on { Some(true) } else if off { Some(false) } else { None };
    Ok(ProviderEdit {
        base_url: args.url.clone(),
        headers: (!headers.is_empty()).then_some(headers),
        model_filter: if args.no_filter { Some(Vec::new()) } else { (!args.filters.is_empty()).then(|| args.filters.clone()) },
        curate_models: flag(args.curate, args.no_curate),
        discover_models: flag(args.discover, args.no_discover),
        max_concurrent: args.max_concurrent,
        requests_per_minute: args.requests_per_minute,
    })
}

async fn edit(client: &Client, args: ProviderEditArgs) -> anyhow::Result<ExitCode> {
    let id = fmt::sanitize_line(&args.id).into_owned();
    let edit = provider_edit(&args)?;
    let key = if args.key_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).context("reading the key from stdin")?;
        Some(line.trim().to_owned()).filter(|k| !k.is_empty())
    } else if args.ask_key {
        read_hidden(&format!("API key for {id}; leave empty to keep the current one: "))?
    } else {
        None
    };
    if edit == ProviderEdit::default() && key.is_none() {
        anyhow::bail!("nothing to change: pass --url, --header, --remove-header, --filter, --no-filter, --curate, --discover (or --no-…), --max-concurrent, --requests-per-minute, or a key");
    }
    let r = client
        .update_provider(&args.id, edit, key.as_deref(), args.force)
        .await
        .with_context(|| format!("changing provider {id}"))?;
    if !r.updated {
        eprintln!(
            "not changed: {}\ncheck the address, the headers and the key, or pass --force to save it anyway",
            fmt::sanitize_line(r.test.as_ref().and_then(|t| t.error.as_deref()).unwrap_or("the connection test failed"))
        );
        return Ok(ExitCode::FAILURE);
    }
    match &r.test {
        Some(t) if t.ok => println!("changed provider {id} ({})", t.models.map(|n| format!("{n} models")).unwrap_or_else(|| "no model list".to_owned())),
        Some(t) => println!("changed provider {id} although the test failed: {}", fmt::sanitize_line(t.error.as_deref().unwrap_or("unknown error"))),
        None => println!("changed provider {id}"),
    }
    if r.key_cleared {
        println!("its key was not carried to the new address; set one with `codado providers edit {id} --ask-key`");
    }
    Ok(ExitCode::SUCCESS)
}

fn report_test(id: &str, ok: bool, latency: Option<u64>, models: Option<u32>, error: Option<&str>) -> ExitCode {
    let id = fmt::sanitize_line(id);
    if ok {
        let ms = latency.map(|l| format!(", {l} ms")).unwrap_or_default();
        println!("{id}: ok ({} models{ms})", models.unwrap_or(0));
        ExitCode::SUCCESS
    } else {
        eprintln!("{id}: {}", fmt::sanitize_line(error.unwrap_or("failed")));
        ExitCode::FAILURE
    }
}

fn print_table<const N: usize>(rows: &[[String; N]]) {
    let mut widths = [0usize; N];
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(unicode_width::UnicodeWidthStr::width(fmt::sanitize_line(cell).as_ref()).min(48));
        }
    }
    for row in rows {
        let line: Vec<String> = row.iter().zip(widths).map(|(c, w)| fmt::pad(&fmt::truncate_width(&fmt::sanitize_line(c), w), w)).collect();
        println!("{}", line.join("  ").trim_end());
    }
}

/// Reads a line from the terminal without echoing it (Backspace edits, Esc or Ctrl+C cancels).
fn read_hidden(prompt: &str) -> anyhow::Result<Option<String>> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    enable_raw_mode().context("cannot read the key without echo; use --key-stdin")?;
    let mut key = String::new();
    let outcome = loop {
        match read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Esc => break Err(anyhow::anyhow!("cancelled")),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break Err(anyhow::anyhow!("cancelled")),
                KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => key.clear(),
                KeyCode::Backspace => {
                    key.pop();
                }
                KeyCode::Char(c) => key.push(c),
                _ => {}
            },
            Ok(Event::Paste(text)) => key.push_str(&text),
            Ok(_) => {}
            Err(e) => break Err(e.into()),
        }
    };
    disable_raw_mode().ok();
    eprintln!();
    outcome?;
    Ok(Some(key.trim().to_owned()).filter(|k| !k.is_empty()))
}
