//! Native preview. Keep the public fixo binary on v1 until the parity gates pass.
use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use fixo_agent::Request;
use fixo_config::{Settings, state_root};
use fixo_core::{AgentMode, Event, Profile, RunResult, TaskOutcome};
use fixo_providers::{Provider, REGISTRY};
use fixo_sandbox::Policy;
use fixo_storage::Store;
use fixo_telemetry::display_text;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::ExitCode,
};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(
    name = "fixo-rs",
    version,
    about = "FIXO native preview",
    after_help = "Local commands: doctor, verify --check <command>, migrate [--dry-run|--status|--rollback], sessions, providers, undo <id>. Use --model and FIXO_API_KEY for agent tasks."
)]
struct Args {
    #[arg(short, long)]
    verbose: bool,
    /// Accept low-risk actions. Does not grant file writes or project trust.
    #[arg(short, long)]
    yes: bool,
    #[arg(short, long)]
    model: Option<String>,
    #[arg(long)]
    provider: Option<String>,
    #[arg(short, long)]
    port: Option<u16>,
    #[arg(short, long)]
    resume: Option<String>,
    #[arg(short,long,num_args=1..)]
    task: Vec<String>,
    #[arg(short, long)]
    diagnose: bool,
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..=1000))]
    max_turns: Option<u32>,
    #[arg(long,value_parser=["guard","os-sandbox"])]
    sandbox_mode: Option<String>,
    #[arg(long,value_parser=["devbox","strict","read-only"])]
    sandbox_profile: Option<String>,
    #[arg(long, conflicts_with = "jsonl")]
    json: bool,
    #[arg(long)]
    jsonl: bool,
    /// Permit access to this project's checkCommand and model settings.
    #[arg(long)]
    trust_project: bool,
    /// Authorize exactly one relative filename. Repeat for other files.
    #[arg(long)]
    allow_edit: Vec<PathBuf>,
    /// Explicitly approve a shell check. Repeat to require several.
    #[arg(long)]
    check: Vec<String>,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    status: bool,
    #[arg(long)]
    rollback: bool,
    /// Copy one built-in provider key to the OS credential store. Never changes v1.
    #[arg(long)]
    credentials: Option<String>,
    #[arg(long)]
    inline: bool,
    #[arg(value_name = "TASK")]
    words: Vec<String>,
}
impl Args {
    fn machine(&self) -> bool {
        self.json || self.jsonl
    }
    fn output(&self, r: &RunResult) -> u8 {
        if self.jsonl {
            print_event(Event::Finished { result: r.clone() })
        } else if self.json {
            println!(
                "{}",
                json!({"schema":1,"result":r,"status":r.status_line(),"exit_code":r.exit_code()})
            )
        } else {
            if !r.response.is_empty() {
                println!("{}", display_text(&r.response))
            }
            for check in &r.checks {
                println!(
                    "{}   {}",
                    if check.passed() { "PASS" } else { "FAIL" },
                    display_text(&check.command)
                );
                if let Some(error) = &check.error {
                    eprintln!("{}", display_text(error))
                }
                if !check.passed() || self.verbose {
                    println!("{}", display_text(&check.output))
                }
            }
            if let Some(id) = &r.session_id {
                println!("session {id}")
            }
            println!("{}", display_text(&r.status_line()));
        }
        r.exit_code()
    }
    fn info(&self, value: Value) -> u8 {
        if self.machine() {
            println!("{}", json!({"schema":1,"type":"info","data":value}))
        } else {
            println!("{value:#}")
        }
        0
    }
}
fn print_event(event: Event) {
    let value = match event {
        Event::Text { .. } => return, // raw deltas can split secrets across events
        Event::Checking { command } => Event::Checking {
            command: display_text(&command),
        },
        e => e,
    };
    println!("{}", json!({"schema":1,"event":value}));
}
fn doctor() -> Value {
    json!({"version":env!("CARGO_PKG_VERSION"),"os":env::consts::OS,"arch":env::consts::ARCH,
 "sandbox_candidate":fixo_sandbox::backend(),"provider_count":REGISTRY.len()-1,
 "requires_node":false,"preview":true,"javascript_plugins":"disabled, migrate to external tools"})
}
fn provider_names() -> Vec<&'static str> {
    REGISTRY.iter().map(|v| v.0).collect()
}
fn root_check(root: &Path, home: &Path) -> Result<()> {
    ensure!(
        root.parent().is_some() && root != home,
        "choose a project workspace"
    );
    if let Some(h) = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        ensure!(
            root != Path::new(&h),
            "choose a project outside the home directory root"
        )
    }
    Ok(())
}
struct Client<'a> {
    root: &'a Path,
    home: &'a Path,
    args: &'a Args,
    store: Store,
    settings: Settings,
    policy: Policy,
}
impl Client<'_> {
    async fn task(
        &self,
        input: &str,
        resume: Option<&str>,
        mode: AgentMode,
        cancel: &CancellationToken,
        emit: &fixo_core::Publish<'_>,
    ) -> Result<RunResult> {
        let model = self
            .settings
            .model
            .as_deref()
            .context("set FIXO_MODEL or pass --model")?;
        let name = self.settings.provider.as_deref().unwrap_or("openai");
        let endpoint = self.settings.endpoint.as_deref();
        let key = if let Ok(key) = env::var("FIXO_API_KEY") {
            key
        } else if endpoint.is_some() {
            String::new()
        } else if let Ok(key) = env::var(format!("{}_API_KEY", name.to_ascii_uppercase())) {
            key
        } else {
            ensure!(REGISTRY.iter().any(|r| r.0 == name), "unknown provider");
            fixo_storage::credentials::get(name)?.unwrap_or_default()
        };
        let provider = Provider::new(name, endpoint, model, key)?;
        let grants = if self.policy.isolate && self.policy.profile != Profile::Devbox {
            &[][..]
        } else {
            self.args.allow_edit.as_slice()
        };
        let request = Request {
            root: self.root,
            task: input,
            model,
            resume,
            mode,
            edits: grants,
            checks: &self.settings.checks,
            policy: self.policy,
            max_turns: self.settings.max_turns.unwrap_or(100).min(1000),
            cancel,
        };
        fixo_agent::run(request, &provider, &self.store, emit).await
    }
    fn undo(&self, id: &str) -> Result<()> {
        let mut ws = fixo_workspace::Workspace::new(self.root)?;
        ws.changes = serde_json::from_value(self.store.changes(self.root, id)?)?;
        ensure!(!ws.changes.is_empty(), "empty change set");
        ws.undo()?;
        self.store.save_changes(self.root, id, &json!({}))
    }
    async fn interactive(&mut self) -> Result<u8> {
        ensure!(
            !self.args.machine(),
            "provide a task when using JSON output"
        );
        let inline = self.args.inline
            || !io::stdin().is_terminal()
            || !io::stdout().is_terminal()
            || matches!(env::var("FIXO_UI").as_deref(), Ok("inline" | "readline"));
        let mut screen = fixo_tui::Screen::open(inline)?;
        screen.push("FIXO Rust preview · /help for commands · edits require --allow-edit");
        let mut resume = self.args.resume.clone();
        if let Some(id) = &resume {
            let (id, history) = self.store.session(self.root, id)?;
            screen.push(&format!("Resumed {id} · {} messages", history.len()));
            resume = Some(id);
        }
        let mut mode = AgentMode::Build;
        loop {
            let title = format!(
                "{mode:?}   {}   {}",
                self.settings.provider.as_deref().unwrap_or("openai"),
                self.settings.model.as_deref().unwrap_or("no model")
            );
            let Some(input) = screen.read(&title)? else {
                break;
            };
            let input = input.trim();
            if input.is_empty() {
                continue;
            }
            let (cmd, arg) = input.split_once(' ').unwrap_or((input, ""));
            let local: Result<Option<String>> = (|| {
                Ok(Some(match cmd{
 "/help"=>"/new  /sessions  /resume ID  /model NAME  /providers  /mode PLAN|BUILD|EXPLORE  /plan TASK  /view-plan  /run-plan REVISION  /skills  /memory  /remember NOTE  /todo  /doctor  /undo ID  /exit".into(),
 "/sessions"|"/session"=>self.store.list(self.root)?.join("\n"),
 "/new"=>{resume=None;"New conversation".into()},
 "/resume"|"/continue"=>{let(id,_)=self.store.session(self.root,arg)?;resume=Some(id.clone());format!("Resumed {id}")},
 "/doctor"=>doctor().to_string(),
 "/memory"=>self.store.memory(self.root)?.join("\n"),
 "/remember"=>{self.store.remember(self.root,&display_text(arg))?;"Note saved locally".into()},
 "/todo"=>self.store.todos(self.root)?.to_string(),
 "/skills"=>fixo_integrations::skills(self.home,self.root,self.args.trust_project)?.into_keys().collect::<Vec<_>>().join("\n"),
 "/providers"=>provider_names().join(" · "),
 "/model"=>{if !arg.is_empty(){self.settings.model=Some(arg.to_owned())}self.settings.model.clone().unwrap_or_default()},
 "/mode"=>{mode=match arg.to_ascii_lowercase().as_str(){"plan"=>AgentMode::Plan,"build"=>AgentMode::Build,"explore"=>AgentMode::Explore,_=>bail!("use PLAN, BUILD or EXPLORE")};format!("Mode {mode:?}")},
 "/view-plan"=>{let (rev,body)=self.store.plan(self.root)?;format!("Revision {rev}\n{body}")},
 "/undo"=>{self.undo(arg)?;"Restored tracked edits".into()},
 "/plan"|"/run-plan" if arg.is_empty()=>bail!("missing plan request or revision"),
 "/plan"|"/run-plan"|"/exit"|"/quit"=>return Ok(None),
 _ if cmd.starts_with('/')=>bail!("unsupported preview command"),
 _=>return Ok(None),
 }))
            })();
            match local {
                Ok(Some(s)) => {
                    screen.push(&s);
                    continue;
                }
                Err(e) => {
                    screen.push(&display_text(&e.to_string()));
                    continue;
                }
                _ => {}
            }
            if matches!(cmd, "/exit" | "/quit") {
                break;
            }
            let token = CancellationToken::new();
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            let emit = move |e| {
                let _ = tx.try_send(e);
            };
            let work = self.task(input, resume.as_deref(), mode, &token, &emit);
            match screen.wait(&title, work, &token, rx).await? {
                Ok(r) => {
                    resume = r.session_id.clone();
                    screen.push(&r.response);
                    screen.push(&r.status_line())
                }
                Err(e) => screen.push(&display_text(&e.to_string())),
            }
        }
        Ok(0)
    }
}
async fn start(args: &Args) -> Result<u8> {
    ensure!(
        args.words.is_empty() || args.task.is_empty(),
        "choose one task"
    );
    let input = if args.task.is_empty() {
        args.words.join(" ")
    } else {
        args.task.join(" ")
    };
    let local = if args.task.is_empty() {
        input.as_str()
    } else {
        ""
    };
    if args.diagnose || local == "doctor" {
        return Ok(args.info(doctor()));
    }
    if local == "providers" {
        return Ok(args.info(json!(provider_names())));
    }
    let home = state_root()?;
    let root = env::current_dir()?;
    if let Some(name) = &args.credentials {
        ensure!(
            local == "migrate" && !args.dry_run && !args.status && !args.rollback,
            "use migrate --credentials <name> separately"
        );
        ensure!(
            REGISTRY.iter().any(|r| r.0 == name),
            "choose a built-in provider"
        );
        fixo_storage::credentials::import(&home, name)?;
        return Ok(args.info(json!({"provider":name,"stored":true})));
    }
    if local == "migrate" {
        ensure!(
            u8::from(args.dry_run) + u8::from(args.status) + u8::from(args.rollback) <= 1,
            "choose a single migration action"
        );
        if args.dry_run {
            return Ok(args.info(fixo_storage::preview(&home)?));
        }
        let mut db = Store::open(&home)?;
        return Ok(args.info(if args.status {
            json!({"imported":db.imported()?})
        } else if args.rollback {
            json!({"removed_imports":db.rollback()?})
        } else {
            db.import(&home)?
        }));
    }
    ensure!(
        !args.dry_run && !args.status && !args.rollback,
        "migration flags require migrate"
    );
    root_check(&root, &home)?;
    let mut settings = Settings::load(&home, &root, args.trust_project)?;
    if let Some(m) = &args.model {
        settings.model = Some(m.clone())
    }
    if let Some(p) = &args.provider {
        settings.provider = Some(p.clone())
    }
    if let Some(port) = args.port {
        ensure!(
            settings.endpoint.is_none(),
            "--port cannot override an explicit endpoint"
        );
        settings.endpoint = Some(format!("http://127.0.0.1:{port}/v1"));
    }
    if args.max_turns.is_some() {
        settings.max_turns = args.max_turns
    }
    for check in &args.check {
        ensure!(!check.trim().is_empty(), "empty check");
        if !settings.checks.contains(check) {
            settings.checks.push(check.clone());
        }
    }
    let profile = match args.sandbox_profile.as_deref() {
        Some("strict") => Profile::Strict,
        Some("read-only") => Profile::ReadOnly,
        Some("devbox") => Profile::Devbox,
        _ => settings.profile,
    };
    let policy = Policy {
        isolate: settings.os_sandbox
            || args.sandbox_mode.as_deref() == Some("os-sandbox")
            || args.sandbox_profile.is_some(),
        profile,
    };
    ensure!(
        !policy.isolate || fixo_sandbox::backend().is_some(),
        "requested OS sandbox unavailable"
    );
    let token = CancellationToken::new();
    let sig = token.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            sig.cancel()
        }
    });
    let emit = |e: Event| {
        if args.jsonl {
            print_event(e)
        }
    };
    if local == "verify" {
        let mut r =
            fixo_verification::verify(&root, &settings.checks, policy, &token, &emit, || {
                fixo_workspace::tree_id(&root).ok()
            })
            .await;
        if r.outcome == TaskOutcome::Changed {
            r.outcome = TaskOutcome::Checked;
        }
        for c in &mut r.checks {
            c.output = display_text(&c.output);
            c.command = display_text(&c.command)
        }
        return Ok(args.output(&r));
    }
    let mut store = Store::open(&home)?;
    store.import_once(&home)?;
    if local == "sessions" {
        return Ok(args.info(json!(store.list(&root)?)));
    }
    let mut c = Client {
        args,
        root: &root,
        home: &home,
        settings,
        policy,
        store,
    };
    if let Some(id) = local.strip_prefix("undo ") {
        c.undo(id)?;
        return Ok(args.info(json!({"undone":id})));
    }
    if local == "/view-plan" {
        let (rev, body) = c.store.plan(&root)?;
        return Ok(args.info(json!({"revision":rev,"content":body})));
    }
    if input.is_empty() {
        return c.interactive().await;
    }
    ensure!(
        !matches!(input.as_str(), "/plan" | "/run-plan"),
        "missing plan request or revision"
    );
    let r = c
        .task(
            &input,
            args.resume.as_deref(),
            AgentMode::Build,
            &token,
            &emit,
        )
        .await?;
    Ok(args.output(&r))
}
fn main() -> ExitCode {
    let args = Args::parse();
    if args.diagnose || (args.task.is_empty() && args.words == ["doctor"]) {
        return ExitCode::from(args.info(doctor()));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    match runtime
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(start(&args)))
    {
        Ok(code) => ExitCode::from(code),
        Err(e) => ExitCode::from(args.output(&RunResult::new(
            TaskOutcome::Failed,
            display_text(&e.to_string()),
        ))),
    }
}
