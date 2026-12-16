use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use relay_agent::{fake::FakeMail, Agent, AgentConfig, Event, Hub, SkillStore};
use relay_core::safety::Policy;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "relay", version, about = "Tell your PC what to do. It does it, fast.")]
struct Cli {
    /// Model: provider:model, or a fallback chain a:x,b:y. Examples: ollama:qwen3-vl,
    /// gemini:gemini-flash-latest, openrouter:<model>:free, anthropic:claude-opus-5-5.
    #[arg(long, short, env = "RELAY_MODEL", global = true)]
    model: Option<String>,
    /// Approve risky steps without asking (blocked commands still never run).
    #[arg(long, global = true)]
    yes: bool,
    /// Never send screenshots, only the element list (fastest; works with text-only models).
    #[arg(long, global = true)]
    no_vision: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// The task, when no subcommand is given: relay "open spotify and play lofi"
    task: Vec<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one task.
    Run {
        task: Vec<String>,
        /// Save the finished task as a skill with this name.
        #[arg(long)]
        learn: Option<String>,
        /// With --learn: name=value turns that value into a skill parameter.
        #[arg(long = "param", value_parser = parse_kv)]
        params: Vec<(String, String)>,
    },
    /// Control this PC from your phone: scan the QR code.
    Serve {
        #[arg(long, default_value_t = 7777)]
        port: u16,
    },
    /// Do a task yourself once; Relay watches and saves it as a skill. Esc twice to finish.
    Teach {
        name: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long = "param", value_parser = parse_kv)]
        params: Vec<(String, String)>,
    },
    /// List saved skills.
    Skills,
    /// See predict-and-check on a simulated mail app: no key, no network, nothing on your PC is touched.
    Demo,
    /// List model providers.
    Models,
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.trim().to_string(), v.to_string()))
        .ok_or_else(|| format!("expected name=value, got {s:?}"))
}

/// Skills that ship with Relay, installed on first run.
const STARTER_SKILLS: &[(&str, &str)] = &[
    ("web-search.relay", include_str!("../../../skills/web-search.relay")),
    ("youtube.relay", include_str!("../../../skills/youtube.relay")),
    ("directions.relay", include_str!("../../../skills/directions.relay")),
    ("dark-mode.relay", include_str!("../../../skills/dark-mode.relay")),
    ("light-mode.relay", include_str!("../../../skills/light-mode.relay")),
];

fn load_skills() -> Result<SkillStore> {
    let dir = home().join("skills");
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        for (file, text) in STARTER_SKILLS {
            std::fs::write(dir.join(file), text)?;
        }
    }
    SkillStore::load(&dir)
}

fn home() -> PathBuf {
    std::env::var_os("RELAY_HOME").map(PathBuf::from).unwrap_or_else(|| {
        let base = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
        PathBuf::from(base).join(".relay")
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::from_path(home().join(".env"));
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("RELAY_LOG"))
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let skills = load_skills()?;
    match cli.cmd {
        Some(Cmd::Demo) => demo().await,
        Some(Cmd::Models) => {
            println!("Providers: {}", relay_llm::preset_names().join(", "));
            println!("Free and local: ollama, lmstudio (on your PC); gemini, groq, openrouter ':free' models, cerebras (free tiers).");
            println!("Any OpenAI-compatible server: RELAY_BASE_URL=http://host:port/v1 and --model custom:<model>.");
            println!("Fallback chain: --model groq:<model>,ollama:<model>");
            Ok(())
        }
        Some(Cmd::Skills) => {
            if skills.all().is_empty() {
                println!("No skills yet. Teach one with `relay teach <name>` or save a run with `relay run --learn <name> ...`.");
            }
            for s in skills.all() {
                println!("{}", s.signature());
            }
            println!("\nFolder: {}", home().join("skills").display());
            Ok(())
        }
        Some(Cmd::Teach { name, description, params }) => teach(&name, &description, &params, skills).await,
        Some(Cmd::Serve { port }) => serve(port, agent(&cli.model, cli.yes, cli.no_vision, skills)?).await,
        Some(Cmd::Run { task, learn, params }) => {
            run(task.join(" "), agent(&cli.model, cli.yes, cli.no_vision, skills)?, learn, params).await
        }
        None if !cli.task.is_empty() => {
            run(cli.task.join(" "), agent(&cli.model, cli.yes, cli.no_vision, skills)?, None, vec![]).await
        }
        None => {
            println!("Usage: relay \"what to do\"   (relay --help for more)");
            Ok(())
        }
    }
}

fn agent(model: &Option<String>, yes: bool, no_vision: bool, skills: SkillStore) -> Result<Arc<Agent>> {
    let spec = model.clone().context(
        "choose a model with --model or RELAY_MODEL, e.g. ollama:qwen3-vl (free, local) or gemini:gemini-flash-latest. See `relay models`.",
    )?;
    let provider = relay_llm::from_spec(&spec)?;
    let hub = Hub::new(yes);
    let cfg = AgentConfig {
        vision: if no_vision { relay_agent::agent::Vision::Never } else { relay_agent::agent::Vision::Auto },
        policy: Policy::Careful,
        ..Default::default()
    };
    Ok(Arc::new(Agent::new(Arc::from(provider), hub, skills, cfg)))
}

/// Print events, and let typed lines answer approvals and questions.
#[cfg(windows)]
fn terminal(hub: &Hub) {
    let mut rx = hub.subscribe();
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            match e {
                Event::Started { text, .. } => println!("▶ {text}"),
                Event::Thinking { turn, model, .. } => println!("… {model} (call {turn})"),
                Event::Acted { text, ms, .. } => println!("  ✓ {text}  [{ms} ms]"),
                Event::Checked { text, ms, .. } => println!("    ✔ {text}  [{ms} ms, no model call]"),
                Event::Surprise { why, .. } => println!("  ↻ {why}"),
                Event::Say { text, .. } => println!("💬 {text}"),
                Event::Ask { text, .. } => println!("❓ {text}\n   type your answer and press Enter"),
                Event::Approval { reason, .. } => println!("⚠ Allow this? {reason}\n   type y or n and press Enter (or approve on your phone)"),
                Event::Resolved { ok, .. } => println!("   {}", if ok { "approved" } else { "denied" }),
                Event::Done { summary, model_calls, actions, checks, ms, .. } => println!(
                    "■ Done: {summary}\n  {model_calls} model call(s), {actions} action(s), {checks} local check(s), {:.1} s",
                    ms as f64 / 1000.0
                ),
                Event::Failed { error, .. } => println!("✗ {error}"),
            }
        }
    });
    let h = hub.clone();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::stdin().lock()).map_while(Result::ok) {
            if let Some(id) = h.any_pending() {
                h.answer(&id, line.trim());
            }
        }
    });
}

#[cfg(windows)]
fn desktop() -> Result<relay_win::WinDesktop> {
    relay_win::WinDesktop::new(relay_win::foreground())
}

#[cfg(windows)]
async fn run(task: String, agent: Arc<Agent>, learn: Option<String>, params: Vec<(String, String)>) -> Result<()> {
    relay_win::init();
    relay_win::launch::warm_up();
    terminal(&agent.hub);
    let stop = Arc::new(AtomicBool::new(false));
    relay_win::watch_escape(stop.clone());
    let d = desktop()?;
    let r = agent.run(&task, &d, stop).await?;
    tokio::time::sleep(Duration::from_millis(50)).await; // let the last events print
    if let (Some(name), true) = (learn, r.ok) {
        let skill = r.recorder.finish(&name, &task, &params);
        let mut store = SkillStore::load(&home().join("skills"))?;
        println!("Saved skill {} to {}", skill.signature(), store.save(skill)?.display());
    }
    Ok(())
}

#[cfg(windows)]
async fn serve(port: u16, agent: Arc<Agent>) -> Result<()> {
    relay_win::init();
    relay_win::launch::warm_up();
    terminal(&agent.hub);
    let console = relay_win::foreground();
    let running: Arc<std::sync::Mutex<Vec<Arc<AtomicBool>>>> = Default::default();

    let stop_all = {
        let running = running.clone();
        Arc::new(move || {
            for s in running.lock().unwrap().iter() {
                s.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })
    };
    // Esc twice on the PC stops everything too.
    let esc = Arc::new(AtomicBool::new(false));
    relay_win::watch_escape(esc.clone());
    {
        let stop_all = stop_all.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if esc.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    stop_all();
                }
            }
        });
    }

    let start_task = {
        let (agent, running) = (agent.clone(), running.clone());
        Arc::new(move |task: String| {
            let (agent, running) = (agent.clone(), running.clone());
            let stop = Arc::new(AtomicBool::new(false));
            running.lock().unwrap().push(stop.clone());
            // Each task gets its own window binding, so tasks run side by side.
            tokio::spawn(async move {
                match relay_win::WinDesktop::new(console) {
                    Ok(d) => {
                        let _ = agent.run(&task, &d, stop.clone()).await;
                    }
                    Err(e) => agent.hub.emit(Event::Failed { task: "-".into(), error: format!("{e:#}") }),
                }
                running.lock().unwrap().retain(|s| !Arc::ptr_eq(s, &stop));
            });
        })
    };

    let frame = Arc::new(move || {
        let w = relay_win::front_except(console);
        relay_win::capture::window(w).ok().map(|s| s.image.bytes)
    });

    let token = relay_remote::new_token();
    let ip = relay_remote::lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "localhost".into());
    let url = format!("http://{ip}:{port}/?token={token}");
    println!("{}", relay_remote::qr(&url));
    println!("Scan with your phone (same Wi-Fi), or open:\n  {url}\nAnyone with this link can control this PC. Ctrl+C to stop.");
    relay_remote::serve(
        ([0, 0, 0, 0], port).into(),
        token,
        relay_remote::Controls { hub: agent.hub.clone(), start_task, stop_all, frame },
    )
    .await
}

#[cfg(windows)]
async fn teach(name: &str, description: &str, params: &[(String, String)], mut store: SkillStore) -> Result<()> {
    relay_win::init();
    println!("Teaching {name:?}: do the task now. Press Esc twice when you are done.");
    let skill = relay_win::teach::record(name, description, |line| println!("  {line}")).await?;
    if skill.steps.is_empty() {
        bail!("nothing was recorded");
    }
    let skill = skill.parameterize(params);
    println!("Saved {} to {}", skill.signature(), store.save(skill)?.display());
    Ok(())
}

#[cfg(not(windows))]
async fn run(_: String, _: Arc<Agent>, _: Option<String>, _: Vec<(String, String)>) -> Result<()> {
    bail!("Relay drives Windows for now; try `relay demo`")
}
#[cfg(not(windows))]
async fn serve(_: u16, _: Arc<Agent>) -> Result<()> {
    bail!("Relay drives Windows for now; try `relay demo`")
}
#[cfg(not(windows))]
async fn teach(_: &str, _: &str, _: &[(String, String)], _: SkillStore) -> Result<()> {
    bail!("Relay drives Windows for now; try `relay demo`")
}

/// The same task two ways on a simulated app, with 600 ms per model call:
/// one step per call (how screen agents usually work) vs. predict-and-check.
async fn demo() -> Result<()> {
    use relay_llm::Scripted;
    let latency = Duration::from_millis(600);
    let step_by_step: Vec<String> = [
        "open \"mail\"",
        "invoke \"New mail\" button",
        "set \"To\" edit \"ravi@example.com\"",
        "set \"Subject\" edit \"Weekly report\"",
        "set \"Body\" \"Numbers attached.\"",
        "invoke \"Send\" button",
        "done \"Sent\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let planned = vec![r#"open "mail"
expect window "Inbox"
invoke "New mail" button
expect exists "To" edit
set "To" edit "ravi@example.com"
set "Subject" edit "Weekly report"
set "Body" "Numbers attached."
invoke "Send" button
expect gone "Send" button
done "Sent the weekly report to Ravi""#
        .to_string()];

    let mut results = vec![];
    for (label, replies) in [("one step per model call", step_by_step), ("Relay predict-and-check", planned)] {
        println!("\n=== {label} ===");
        let hub = Hub::new(true);
        terminal_quiet(&hub);
        let agent =
            Agent::new(Arc::new(Scripted::new(replies, latency)), hub, SkillStore::default(), AgentConfig::default());
        let app = FakeMail::new(Duration::from_millis(150));
        let r = agent.run("Email Ravi the weekly report", &app, Arc::new(AtomicBool::new(false))).await?;
        println!("{} model calls, {} actions, {:.1} s", r.model_calls, r.actions, r.ms as f64 / 1000.0);
        results.push(r);
    }
    println!(
        "\nSame task, {:.1}x faster, {} fewer model calls.",
        results[0].ms as f64 / results[1].ms.max(1) as f64,
        results[0].model_calls - results[1].model_calls
    );
    Ok(())
}

fn terminal_quiet(hub: &Hub) {
    let mut rx = hub.subscribe();
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            match e {
                Event::Thinking { turn, .. } => println!("… model call {turn}"),
                Event::Acted { text, .. } => println!("  ✓ {text}"),
                Event::Checked { text, ms, .. } => println!("    ✔ {text}  [{ms} ms, checked locally]"),
                _ => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn starter_skills_parse() {
        for (file, text) in super::STARTER_SKILLS {
            let s = relay_core::skill::Skill::parse(text).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert!(!s.steps.is_empty(), "{file}");
        }
        let dark = relay_core::skill::Skill::parse(super::STARTER_SKILLS[3].1).unwrap();
        let relay_core::plan::Action::Shell { command } = &dark.steps[0].action else { panic!() };
        assert!(command.contains(r"HKCU:\Software\Microsoft"), "{command}");
    }
}
