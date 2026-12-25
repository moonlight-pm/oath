//! Remote model providers: models on someone else's machine (R64, R70, R100). Everything else about
//! a session stays as it is on a local model: the tools run in their box, and the box has no route
//! here. Three things are shared by every remote provider, and they live in this file. Each
//! provider has its own key file, which only this process and curl ever hold, and a compiled-in
//! HTTPS host it can never leave. What the model reads leaves the machine. And every turn can cost
//! money or credits, so a session has a budget, and what fails is tried again only when it can help.
//!
//! curl runs in a box of its own, with the network and nothing of `home`'s. It holds the key while
//! it talks, so an exploit of its TLS or HTTP has that and no more: no files, no `sudo`, and
//! through Landlock no port but HTTPS and DNS, so not the machine's SSH or anything else on the
//! network.

use crate::chat::{self, Delta, Finish, Tool, Turn};
use crate::json::{self, n, obj, s, Value};
use crate::model::{self, Cancel, Endpoint, Reply};
use crate::{agent, inner, landlock, sandbox, serve, sys};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const O_NOFOLLOW: i32 = 0o400000;
const CHOICE_NAME: &str = "use.json";
const SPENT_NAME: &str = "spent";
const CREDITS_NAME: &str = "credits";
const MAX_KEY: u64 = 1024;
const MAX_MODEL: usize = 128;
/// What an OpenRouter session may spend when nobody has said. A cheap model does a lot for this,
/// and a dear one stops soon enough to be noticed. The key's own limit is what stops everything.
const DEFAULT_OPENROUTER_BUDGET: f64 = 1.0;
/// What a Gab AI session may spend in credits when nobody has said.
const DEFAULT_GAB_BUDGET: f64 = 100.0;
/// Of one turn. A reasoning model thinks first, and is billed by what it uses, not by this.
const MAX_OUTPUT: u64 = 32768;
const TRIES: u32 = 4;
/// Before each try again, when the server names no time of its own.
const BACKOFF_SECS: [u64; 3] = [2, 5, 15];
/// A wait past this is a limit to tell the person about, not one to sit through.
const MAX_WAIT_SECS: u64 = 300;

/// The box has what curl needs to run, to resolve a name and to check a certificate, whose roots are
/// in the store beside it. Not the rest of `/etc`.
const SYSTEM: &[&str] = &["/bin", "/lib", "/oath/store"];
const NAMES: &[&str] = &["/etc/resolv.conf", "/etc/hosts", "/etc/nsswitch.conf"];
const TMPFS_BYTES: u64 = 16 << 20;
/// HTTPS, and DNS for an answer too long for UDP.
const PORTS: &[u16] = &[443, 53];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    OpenRouter,
    Gab,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetUnit {
    Dollars,
    Credits,
}

impl Provider {
    pub fn parse(name: &str) -> Option<Provider> {
        match name {
            "openrouter" => Some(Provider::OpenRouter),
            "gab" | "gab.ai" => Some(Provider::Gab),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Provider::OpenRouter => "openrouter",
            Provider::Gab => "gab",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::OpenRouter => "OpenRouter",
            Provider::Gab => "Gab AI",
        }
    }

    /// Compiled-in HTTPS base URL: a provider's key can never be sent anywhere else.
    pub fn base_url(self) -> &'static str {
        match self {
            Provider::OpenRouter => "https://openrouter.ai/api",
            Provider::Gab => "https://gab.ai",
        }
    }

    pub fn key_name(self) -> &'static str {
        match self {
            Provider::OpenRouter => "openrouter.key",
            Provider::Gab => "gab.key",
        }
    }

    pub fn key_hint(self) -> &'static str {
        match self {
            Provider::OpenRouter => "`writ key` takes one",
            Provider::Gab => "`writ key gab` takes one",
        }
    }

    fn unit(self) -> BudgetUnit {
        match self {
            Provider::OpenRouter => BudgetUnit::Dollars,
            Provider::Gab => BudgetUnit::Credits,
        }
    }

    fn default_budget(self) -> f64 {
        match self {
            Provider::OpenRouter => DEFAULT_OPENROUTER_BUDGET,
            Provider::Gab => DEFAULT_GAB_BUDGET,
        }
    }
}

pub struct Settings {
    pub provider: Provider,
    pub model: String,
    pub context: u64,
    pub max_output: u64,
    pub budget: f64,
}

pub enum Choice {
    Local,
    Remote(Settings),
}

/// What a session has spent, kept separate per unit so dollars and credits never mix.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spent {
    pub dollars: f64,
    pub credits: f64,
}

fn config_dir(home: &Path) -> PathBuf {
    home.join(".config/writ")
}

fn choice_path(home: &Path) -> PathBuf {
    config_dir(home).join(CHOICE_NAME)
}

fn key_path(home: &Path, provider: Provider) -> PathBuf {
    config_dir(home).join(provider.key_name())
}

fn parse_choice(text: &str) -> Result<Choice, String> {
    let v = json::parse(text)?;
    match v.get("provider").and_then(|p| p.str()) {
        Some("local") => Ok(Choice::Local),
        Some(name) => {
            let provider = Provider::parse(name).ok_or_else(|| format!("no provider called {name:?}"))?;
            let number = |k: &str| v.get(k).and_then(|x| x.u64()).ok_or(format!("no {k}"));
            Ok(Choice::Remote(Settings {
                provider,
                model: v.get("model").and_then(|m| m.str()).ok_or("no model")?.to_string(),
                context: number("context")?,
                max_output: number("max_output")?,
                budget: v.get("budget").and_then(|b| b.f64()).filter(|b| *b > 0.0).ok_or("no budget")?,
            }))
        }
        None => Err("no provider called None".into()),
    }
}

fn choice_text(c: &Choice) -> String {
    match c {
        Choice::Local => obj([("provider", s("local"))]).text(),
        Choice::Remote(o) => obj([
            ("provider", s(o.provider.id())),
            ("model", s(&o.model)),
            ("context", n(o.context)),
            ("max_output", n(o.max_output)),
            ("budget", Value::Num(o.budget.to_string())),
        ])
        .text(),
    }
}

/// What `writ use` last settled on. A local model, until it has settled on anything.
pub fn chosen(home: &Path) -> Result<Choice, String> {
    let path = choice_path(home);
    match fs::read_to_string(&path) {
        Ok(t) => parse_choice(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Choice::Local),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn save_choice(home: &Path, c: &Choice) -> Result<(), String> {
    let dir = config_dir(home);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = choice_path(home);
    fs::write(&path, choice_text(c)).map_err(|e| format!("{}: {e}", path.display()))
}

/// What can go in a header and a line of curl's config, whatever a file holds.
fn check_key(key: &str) -> Result<(), String> {
    let fit = !key.is_empty() && key.len() <= MAX_KEY as usize && key.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'));
    if !fit {
        return Err("that does not look like a key: it is one line, of letters, digits and punctuation".into());
    }
    // `OPENROUTER_API_KEY=sk-or-v1-...` or `GAB_API_KEY=...`, pasted from a file. Sent as it
    // stands, the provider refuses it and says nothing of why. The line is a secret, so it is
    // never in what comes back.
    if key.contains('=') {
        return Err("that is a line like NAME=value, not a key: it wants the key alone".into());
    }
    Ok(())
}

/// The key, from its file: read when it is needed and not kept, and refused if the file is a link,
/// or anyone but this account could have read it.
fn read_key(home: &Path, provider: Provider) -> Result<String, String> {
    let path = key_path(home, provider);
    let f = fs::OpenOptions::new().read(true).custom_flags(O_NOFOLLOW).open(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("no {} key: {}", provider.label(), provider.key_hint()),
        _ => format!("{}: {e}", path.display()),
    })?;
    let m = f.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
    if !m.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if m.uid() != unsafe { sys::getuid() } {
        return Err(format!("{} is another account's", path.display()));
    }
    if m.mode() & 0o077 != 0 {
        return Err(format!("anyone could read {}: chmod 600 it, and make a new key", path.display()));
    }
    let mut text = String::new();
    f.take(MAX_KEY + 1).read_to_string(&mut text).map_err(|e| format!("{}: {e}", path.display()))?;
    let key = text.trim();
    check_key(key).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(key.to_string())
}

/// Whether there is a key that could be used, and not what it is.
pub fn check_key_file(home: &Path, provider: Provider) -> Result<(), String> {
    read_key(home, provider).map(|_| ())
}

fn save_key(home: &Path, provider: Provider, key: &str) -> Result<(), String> {
    let dir = config_dir(home);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = key_path(home, provider);
    let new = dir.join(format!("{}.{}", provider.key_name(), std::process::id()));
    let _ = fs::remove_file(&new);
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(O_NOFOLLOW).open(&new).map_err(|e| format!("{}: {e}", new.display()))?;
    f.write_all(key.as_bytes()).and_then(|_| f.write_all(b"\n")).and_then(|_| f.sync_all()).map_err(|e| format!("{}: {e}", new.display()))?;
    fs::rename(&new, &path).map_err(|e| format!("{}: {e}", path.display()))
}

static SAVED_TERMINAL: OnceLock<sys::Termios> = OnceLock::new();

fn put_echo_back() {
    if let Some(t) = SAVED_TERMINAL.get() {
        unsafe { sys::tcsetattr(0, sys::TCSANOW, t) };
    }
}

extern "C" fn on_signal(signal: i32) {
    put_echo_back();
    unsafe { sys::_exit(128 + signal) }
}

/// One line from a person, unseen, or from whatever is piped in.
fn read_secret(provider: Provider) -> Result<String, String> {
    let terminal = unsafe { sys::isatty(0) } == 1;
    if terminal {
        let mut saved = sys::Termios::zeroed();
        if unsafe { sys::tcgetattr(0, &mut saved) } != 0 {
            return Err("this terminal cannot be set up".into());
        }
        let _ = SAVED_TERMINAL.set(saved);
        eprint!("{} key (it will not show): ", provider.label());
        unsafe {
            sys::signal(sys::SIGINT, on_signal as *const () as usize);
            sys::signal(sys::SIGTERM, on_signal as *const () as usize);
            sys::signal(sys::SIGHUP, on_signal as *const () as usize);
            sys::tcsetattr(0, sys::TCSANOW, &saved.without_echo());
        }
    }
    let mut line = Vec::new();
    let got = std::io::stdin().lock().take(MAX_KEY + 1).read_until(b'\n', &mut line);
    if terminal {
        put_echo_back();
        eprintln!();
    }
    got.map_err(|e| e.to_string())?;
    String::from_utf8(line).map(|l| l.trim().to_string()).map_err(|_| "that does not look like a key".to_string())
}

enum KeyWord {
    Refused,
    Fine(String),
    NoAnswer(String),
}

fn describe_gab_credits(v: &Value) -> String {
    let num = |k: &str| v.get(k).and_then(|x| x.f64());
    match num("total_available") {
        Some(total) => {
            let mut detail = Vec::new();
            if let (Some(rem), Some(all)) = (num("monthly_remaining"), num("monthly_credits")) {
                detail.push(format!("{} of {} monthly", credit_num(rem), credit_num(all)));
            }
            if let Some(p) = num("purchased_credits").filter(|p| *p > 0.0) {
                detail.push(format!("{} purchased", credit_num(p)));
            }
            if detail.is_empty() {
                format!("this account has {} available", format_credits(total))
            } else {
                format!("this account has {} available ({})", format_credits(total), detail.join(", "))
            }
        }
        None => "Gab AI accepted that key".to_string(),
    }
}

/// What the provider says of a key: whether it knows it, and what could be spent with it.
fn ask_about_key(provider: Provider, key: &str) -> KeyWord {
    let ep = Endpoint::Remote { provider, key: Some(key.to_string()), headers: Vec::new() };
    let path = match provider {
        Provider::OpenRouter => "/v1/key",
        Provider::Gab => "/v1/credits",
    };
    match model::get(&ep, path) {
        Err(e) => KeyWord::NoAnswer(e),
        Ok((401 | 403, _)) => KeyWord::Refused,
        Ok((200, body)) => {
            let v = json::parse(&String::from_utf8_lossy(&body)).unwrap_or(Value::Null);
            match provider {
                Provider::OpenRouter => {
                    let d = v.get("data");
                    let number = |k: &str| d.and_then(|d| d.get(k)).and_then(|x| x.f64());
                    KeyWord::Fine(match (number("limit"), number("limit_remaining")) {
                        (Some(limit), Some(left)) => format!("this key has {} left of its {} limit", format_dollars(left), format_dollars(limit)),
                        _ => "this key has no spend limit, so only writ's budget stands between a runaway and your balance: set one at openrouter.ai/settings/keys".to_string(),
                    })
                }
                Provider::Gab => KeyWord::Fine(describe_gab_credits(&v)),
            }
        }
        Ok((other, _)) => KeyWord::NoAnswer(format!("it answered {other}")),
    }
}

/// `writ key [openrouter|gab]`.
pub fn key_main(args: &[OsString]) -> Result<i32, String> {
    let provider = match args {
        [] => Provider::OpenRouter,
        [one] => {
            let name = one.to_string_lossy();
            Provider::parse(&name).ok_or_else(|| format!("unknown provider {name}: use `openrouter` or `gab`"))?
        }
        _ => return Err("writ key takes at most one provider (`openrouter` or `gab`): it asks, or reads what is piped in".into()),
    };
    let home = sandbox::home()?;
    let key = read_secret(provider)?;
    check_key(&key)?;
    let word = ask_about_key(provider, &key);
    if matches!(word, KeyWord::Refused) {
        return Err(format!("{} refused that key, and it was not saved", provider.label()));
    }
    save_key(&home, provider, &key)?;
    println!("saved in {}, for this account only", key_path(&home, provider).display());
    match word {
        KeyWord::Fine(t) => println!("{t}"),
        KeyWord::NoAnswer(e) => println!("{} could not be asked about it: {}", provider.label(), e.trim()),
        KeyWord::Refused => {}
    }
    Ok(0)
}

pub fn format_dollars(v: f64) -> String {
    if v < 0.01 && v != 0.0 {
        format!("${v:.4}")
    } else {
        format!("${v:.2}")
    }
}

fn credit_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
    }
}

pub fn format_credits(v: f64) -> String {
    let n = credit_num(v);
    if n == "1" {
        "1 credit".to_string()
    } else {
        format!("{n} credits")
    }
}

fn format_amount(unit: BudgetUnit, v: f64) -> String {
    match unit {
        BudgetUnit::Dollars => format_dollars(v),
        BudgetUnit::Credits => format_credits(v),
    }
}

fn price(v: f64) -> String {
    if v < 0.1 {
        format!("${v:.3}")
    } else {
        format!("${v:.2}")
    }
}

/// A model's name as OpenRouter writes it, `author/name` and maybe a `:variant`. It goes into a path.
fn good_openrouter_model(m: &str) -> bool {
    let Some((author, name)) = m.split_once('/') else { return false };
    let plain = |t: &str| !t.is_empty() && !t.starts_with(['.', '-', ':']) && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'));
    plain(author) && plain(name) && !author.contains(':') && !m.contains("..")
}

/// A model's id or alias on Gab AI (`arya`, `auto`, `deepseek-v4-1-flash-abliterated`,
/// `anthropic/claude-opus-5-6`, `gab/auto`).
fn good_gab_model(m: &str) -> bool {
    !m.is_empty()
        && m.len() <= MAX_MODEL
        && !m.starts_with(['.', '-', ':', '/'])
        && !m.ends_with('/')
        && !m.contains("..")
        && !m.contains("//")
        && m.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/'))
}

/// What is known of an OpenRouter model's routes that keep no data and offer tools.
#[derive(Debug, PartialEq)]
struct OpenRouterFacts {
    routes: usize,
    caching: usize,
    context: u64,
    max_output: u64,
    prompt: (f64, f64),
    completion: (f64, f64),
}

/// From OpenRouter's list of routes that keep no data. The smallest context: any of them can be
/// chosen. The largest limit on output, or a limit past some routes would leave none.
fn openrouter_facts_of(catalog: &Value, model: &str) -> Result<OpenRouterFacts, String> {
    let base = model.split(':').next().unwrap_or(model);
    let rows = catalog.get("data").and_then(|d| d.arr()).ok_or("OpenRouter's list of routes makes no sense")?;
    let of_model: Vec<&Value> = rows.iter().filter(|r| r.get("model_id").and_then(|m| m.str()) == Some(base)).collect();
    if of_model.is_empty() {
        return Err(format!("{model} has no route that promises to keep nothing"));
    }
    let tools = |r: &&Value| r.get("supported_parameters").and_then(|p| p.arr()).is_some_and(|p| p.iter().any(|x| x.str() == Some("tools")));
    let usable: Vec<&Value> = of_model.into_iter().filter(tools).collect();
    if usable.is_empty() {
        return Err(format!("no route for {model} that keeps nothing offers tools, and writ does not read calls out of text"));
    }
    let count = |k: &str| usable.iter().filter_map(|r| r.get(k).and_then(|x| x.u64())).collect::<Vec<u64>>();
    let rate = |k: &str| {
        let per_token = usable.iter().filter_map(|r| r.get("pricing")?.get(k)?.str()?.parse::<f64>().ok());
        let per_million: Vec<f64> = per_token.map(|p| p * 1e6).collect();
        let low = per_million.iter().copied().fold(f64::INFINITY, f64::min);
        let high = per_million.iter().copied().fold(0.0, f64::max);
        (if low.is_finite() { low } else { 0.0 }, high)
    };
    Ok(OpenRouterFacts {
        routes: usable.len(),
        caching: usable.iter().filter(|r| r.get("supports_implicit_caching") == Some(&Value::Bool(true))).count(),
        context: count("context_length").into_iter().min().ok_or(format!("no route for {model} says how long its context is"))?,
        max_output: count("max_completion_tokens").into_iter().max().unwrap_or(MAX_OUTPUT).min(MAX_OUTPUT),
        prompt: rate("prompt"),
        completion: rate("completion"),
    })
}

fn openrouter_list_of(catalog: &Value, filter: Option<&str>) -> Result<Vec<String>, String> {
    let rows = catalog.get("data").and_then(|d| d.arr()).ok_or("OpenRouter's list of routes makes no sense")?;
    let q = filter.map(str::to_ascii_lowercase);
    let mut by_id: BTreeMap<&str, (u64, usize)> = BTreeMap::new();
    for r in rows {
        let Some(id) = r.get("model_id").and_then(|m| m.str()) else { continue };
        let tools = r.get("supported_parameters").and_then(|p| p.arr()).is_some_and(|p| p.iter().any(|x| x.str() == Some("tools")));
        let Some(ctx) = r.get("context_length").and_then(|x| x.u64()).filter(|c| *c > 0) else { continue };
        if !tools {
            continue;
        }
        if let Some(q) = &q {
            if !id.to_ascii_lowercase().contains(q) {
                continue;
            }
        }
        by_id
            .entry(id)
            .and_modify(|(min_ctx, routes)| {
                *min_ctx = (*min_ctx).min(ctx);
                *routes += 1;
            })
            .or_insert((ctx, 1));
    }
    Ok(by_id
        .into_iter()
        .map(|(id, (ctx, routes))| format!("{id:<46} {:>6}k ctx  {routes} ZDR", ctx / 1000))
        .collect())
}

fn openrouter_catalog() -> Result<Value, String> {
    let open = Endpoint::Remote { provider: Provider::OpenRouter, key: None, headers: Vec::new() };
    let (status, body) = model::get(&open, "/v1/endpoints/zdr")?;
    if status != 200 {
        return Err(format!("OpenRouter's list of routes answered {status}"));
    }
    json::parse(&String::from_utf8_lossy(&body)).map_err(|e| format!("OpenRouter's list of routes: {e}"))
}

fn openrouter_facts(model: &str) -> Result<OpenRouterFacts, String> {
    let catalog = openrouter_catalog()?;
    let found = openrouter_facts_of(&catalog, model);
    if found.is_err() {
        // Which is it: a model it has never heard of says more than one with no route.
        let base = model.split(':').next().unwrap_or(model);
        let open = Endpoint::Remote { provider: Provider::OpenRouter, key: None, headers: Vec::new() };
        if let Ok((404, _)) = model::get(&open, &format!("/v1/models/{base}/endpoints")) {
            return Err(format!("OpenRouter has no model called {model}"));
        }
    }
    found
}

/// What is known of a model in Gab AI's public `/v1/models` catalog.
#[derive(Debug, PartialEq)]
struct GabFacts {
    id: String,
    owned_by: String,
    context: u64,
    max_output: u64,
    base_cost: Option<f64>,
    context_threshold: Option<u64>,
    is_plus_only: bool,
}

fn cap(row: &Value, name: &str) -> bool {
    row.get("capabilities").and_then(|c| c.get(name)) == Some(&Value::Bool(true))
}

fn gab_facts_of(catalog: &Value, model: &str) -> Result<GabFacts, String> {
    let rows = catalog.get("data").and_then(|d| d.arr()).ok_or("Gab AI's list of models makes no sense")?;
    let found = rows.iter().find(|r| r.get("id").and_then(|m| m.str()) == Some(model)).or_else(|| {
        rows.iter().find(|r| {
            r.get("aliases")
                .and_then(|a| a.arr())
                .is_some_and(|a| a.iter().any(|x| x.str() == Some(model)))
        })
    });
    let row = found.ok_or_else(|| format!("Gab AI has no model called {model}"))?;
    let id = row.get("id").and_then(|m| m.str()).unwrap_or(model).to_string();
    if !cap(row, "text") {
        return Err(format!("{id} is not a text model"));
    }
    if !cap(row, "function_calling") {
        return Err(format!("{id} does not offer tools, and writ does not read calls out of text"));
    }
    if !cap(row, "streaming") {
        return Err(format!("{id} does not support streaming"));
    }
    let context = row.get("context_window").and_then(|x| x.u64()).filter(|c| *c > 0).ok_or_else(|| format!("{id} does not say how long its context is"))?;
    let max_output = row.get("max_output_tokens").and_then(|x| x.u64()).filter(|m| *m > 0).unwrap_or(MAX_OUTPUT).min(MAX_OUTPUT).max(256);
    let credit_cost = row.get("credit_cost");
    let base_cost = credit_cost.and_then(|c| c.get("base_cost")).and_then(|v| v.f64());
    let context_threshold = credit_cost.and_then(|c| c.get("context_threshold")).and_then(|v| v.u64());
    let is_plus_only = row.get("is_plus_only") == Some(&Value::Bool(true));
    let owned_by = row.get("owned_by").and_then(|o| o.str()).unwrap_or("").to_string();
    Ok(GabFacts { id, owned_by, context, max_output, base_cost, context_threshold, is_plus_only })
}

fn gab_list_of(catalog: &Value, filter: Option<&str>) -> Result<Vec<String>, String> {
    let rows = catalog.get("data").and_then(|d| d.arr()).ok_or("Gab AI's list of models makes no sense")?;
    let q = filter.map(str::to_ascii_lowercase);
    let mut items: Vec<(String, u64, String, String)> = Vec::new();
    for r in rows {
        if !cap(r, "text") || !cap(r, "function_calling") || !cap(r, "streaming") {
            continue;
        }
        let Some(id) = r.get("id").and_then(|m| m.str()) else { continue };
        let Some(ctx) = r.get("context_window").and_then(|x| x.u64()).filter(|c| *c > 0) else { continue };
        let owner = r.get("owned_by").and_then(|o| o.str()).unwrap_or("");
        if let Some(q) = &q {
            let in_id = id.to_ascii_lowercase().contains(q);
            let in_owner = owner.to_ascii_lowercase().contains(q);
            let in_alias = r.get("aliases").and_then(|a| a.arr()).is_some_and(|a| a.iter().any(|x| x.str().is_some_and(|s| s.to_ascii_lowercase().contains(q))));
            let in_rec = r.get("recommended_for").and_then(|a| a.arr()).is_some_and(|a| a.iter().any(|x| x.str().is_some_and(|s| s.to_ascii_lowercase().contains(q))));
            if !in_id && !in_owner && !in_alias && !in_rec {
                continue;
            }
        }
        let cost = match r.get("credit_cost").and_then(|c| c.get("base_cost")).and_then(|v| v.f64()) {
            Some(c) => format!("{} base", format_credits(c)),
            None => "included".to_string(),
        };
        items.push((id.to_string(), ctx, cost, owner.to_string()));
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(items
        .into_iter()
        .map(|(id, ctx, cost, owner)| {
            let by = if owner.is_empty() { String::new() } else { format!("  ({owner})") };
            format!("{id:<40} {:>5}k ctx  {cost:<16}{by}", ctx / 1000)
        })
        .collect())
}

fn gab_catalog() -> Result<Value, String> {
    let open = Endpoint::Remote { provider: Provider::Gab, key: None, headers: Vec::new() };
    let (status, body) = model::get(&open, "/v1/models")?;
    if status != 200 {
        return Err(format!("Gab AI's list of models answered {status}"));
    }
    json::parse(&String::from_utf8_lossy(&body)).map_err(|e| format!("Gab AI's list of models: {e}"))
}

fn range((low, high): (f64, f64)) -> String {
    if price(low) == price(high) {
        price(low)
    } else {
        format!("{}–{}", price(low), price(high))
    }
}

fn say_settings(o: &Settings) -> String {
    format!("{}: {}, a {}-token context, at most {} a session", o.provider.id(), o.model, o.context, format_amount(o.provider.unit(), o.budget))
}

fn use_remote(provider: Provider, home: &Path, args: &[OsString], say: &mut dyn FnMut(&str)) -> Result<String, String> {
    let before = match chosen(home) {
        Ok(Choice::Remote(o)) if o.provider == provider => Some(o),
        _ => None,
    };
    let mut model = None;
    let mut budget = None;
    let mut list = false;
    let mut filter = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--list") => list = true,
            Some("--budget") => {
                let raw = it.next().and_then(|v| v.to_str());
                let v: Option<f64> = raw.and_then(|v| {
                    let s = if provider.unit() == BudgetUnit::Dollars { v.trim_start_matches('$') } else { v };
                    s.parse().ok()
                });
                let what = match provider.unit() {
                    BudgetUnit::Dollars => "dollars",
                    BudgetUnit::Credits => "credits",
                };
                budget = Some(v.filter(|b| b.is_finite() && *b > 0.0).ok_or_else(|| format!("--budget takes {what}, more than none"))?);
            }
            Some(m) if !m.starts_with("--") && list && filter.is_none() => filter = Some(m.to_string()),
            Some(m) if !m.starts_with("--") && !list && model.is_none() => model = Some(m.to_string()),
            _ => return Err(format!("unknown argument {}", a.to_string_lossy())),
        }
    }
    if list {
        say(&format!("asking {} for its models", provider.label()));
        let lines = match provider {
            Provider::OpenRouter => openrouter_list_of(&openrouter_catalog()?, filter.as_deref())?,
            Provider::Gab => gab_list_of(&gab_catalog()?, filter.as_deref())?,
        };
        if lines.is_empty() {
            return Ok(format!("no matching tool-capable models on {}", provider.label()));
        }
        let count = lines.len();
        let mut out = lines.join("\n");
        out.push_str(&format!("\n{count} tool-capable models on {}", provider.label()));
        return Ok(out);
    }

    let model = model.or(before.as_ref().map(|o| o.model.clone())).ok_or_else(|| match provider {
        Provider::OpenRouter => "which model? `writ use openrouter AUTHOR/NAME`, as openrouter.ai/models writes it".to_string(),
        Provider::Gab => "which model? `writ use gab MODEL` (for example `arya`, `auto`, or `writ use gab --list`)".to_string(),
    })?;
    let valid = match provider {
        Provider::OpenRouter => good_openrouter_model(&model),
        Provider::Gab => good_gab_model(&model),
    };
    if !valid {
        return Err(match provider {
            Provider::OpenRouter => format!("{model} is not a model's name: it is AUTHOR/NAME, as openrouter.ai/models writes it"),
            Provider::Gab => format!("{model} is not a model's name: use an id from `writ use gab --list`"),
        });
    }

    say(&format!("asking {} about it", provider.label()));
    let budget = budget.or(before.map(|o| o.budget)).unwrap_or_else(|| provider.default_budget());
    let settings = match provider {
        Provider::OpenRouter => {
            let f = openrouter_facts(&model)?;
            say(&format!(
                "what the model reads leaves this machine, for OpenRouter and the host it picks: {} routes for this model promise to keep nothing, which cannot be checked from here",
                f.routes
            ));
            say(&format!("{} a million tokens in, {} out; {} of the {} routes cache what they have read", range(f.prompt), range(f.completion), f.caching, f.routes));
            Settings { provider, model, context: f.context, max_output: f.max_output, budget }
        }
        Provider::Gab => {
            let f = gab_facts_of(&gab_catalog()?, &model)?;
            say("what the model reads leaves this machine, for Gab AI and its model providers");
            let mut cost_line = match (f.base_cost, f.context_threshold) {
                (Some(c), Some(t)) => format!("{} base (scales past {t} context tokens)", format_credits(c)),
                (Some(c), None) => format!("{} base", format_credits(c)),
                (None, _) => "included (no base credit cost)".to_string(),
            };
            if f.is_plus_only {
                cost_line.push_str("; requires Gab AI Plus");
            }
            if !f.owned_by.is_empty() {
                cost_line.push_str(&format!(" ({})", f.owned_by));
            }
            say(&cost_line);
            Settings { provider, model: f.id, context: f.context, max_output: f.max_output, budget }
        }
    };

    match read_key(home, provider) {
        Err(e) => say(&e),
        Ok(key) => match ask_about_key(provider, &key) {
            KeyWord::Fine(t) => say(&t),
            KeyWord::Refused => say(&format!("{} refuses the key it has: {}", provider.label(), provider.key_hint())),
            KeyWord::NoAnswer(e) => say(&format!("{} could not be asked about the key: {}", provider.label(), e.trim())),
        },
    }
    if serve::status(home).starts_with("load") {
        say("the local model stays loaded, holding its memory: `writ llama stop` frees it");
    }
    let c = Choice::Remote(settings);
    save_choice(home, &c)?;
    let Choice::Remote(o) = &c else { unreachable!() };
    Ok(say_settings(o))
}

/// Which model, or switch to one. What comes back is one line (or a list) to show.
pub fn choose(home: &Path, args: &[OsString], say: &mut dyn FnMut(&str), cancel: &Cancel) -> Result<String, String> {
    match args.first().and_then(|a| a.to_str()) {
        None => Ok(match chosen(home)? {
            Choice::Local => format!("local: {}", serve::status(home)),
            Choice::Remote(o) => {
                if let Err(e) = read_key(home, o.provider) {
                    say(&e);
                }
                say_settings(&o)
            }
        }),
        Some("local") => {
            let line = serve::use_local(home, &args[1..], say, cancel)?;
            // Only now: a model that would not load is not what later sessions should try.
            save_choice(home, &Choice::Local)?;
            Ok(line)
        }
        Some(name) => match Provider::parse(name) {
            Some(provider) => use_remote(provider, home, &args[1..], say),
            None => Err(format!("{name} is not a model writ can use: `local`, `openrouter AUTHOR/NAME`, or `gab MODEL`")),
        },
    }
}

/// `writ use`.
pub fn use_main(args: &[OsString]) -> Result<i32, String> {
    println!("{}", choose(&sandbox::home()?, args, &mut |t| eprintln!("writ: {t}"), &Cancel::default())?);
    Ok(0)
}

/// The model in use, said once as a session starts, with how it will run.
pub fn about(home: &Path) -> String {
    match chosen(home) {
        Ok(Choice::Remote(o)) => format!("{} on {}", o.model, o.provider.label()),
        Ok(Choice::Local) => format!("local, {}", serve::about(home)),
        Err(e) => e,
    }
}

/// One line on the model in use, for the status row.
pub fn status_line(home: &Path) -> String {
    match chosen(home) {
        Ok(Choice::Remote(o)) => format!("{} on {}", o.model, o.provider.label()),
        Ok(Choice::Local) => serve::status(home),
        Err(e) => e,
    }
}

/// What a session has spent, in its provider's unit.
struct Spend {
    provider: Provider,
    file: Option<PathBuf>,
    spent: f64,
    budget: f64,
    /// OpenRouter did not say what a turn cost, so nothing here can be trusted to hold.
    unknown: bool,
}

impl Spend {
    fn add(&mut self, amount: f64) {
        self.spent += amount;
        if let Some(f) = &self.file {
            // If this fails, the session still counts; only one that goes on later starts lower.
            let _ = fs::write(f, self.spent.to_string());
        }
    }

    fn over(&self) -> Option<String> {
        if self.unknown {
            return Some("OpenRouter did not say what a turn cost, so the budget cannot hold: this stops here, and only the key's own limit is left".into());
        }
        let unit = self.provider.unit();
        let arg = match unit {
            BudgetUnit::Dollars => "DOLLARS",
            BudgetUnit::Credits => "CREDITS",
        };
        (self.spent >= self.budget).then(|| {
            format!(
                "this session has spent {} of its {} budget: `/use {} --budget {arg}` gives it more",
                format_amount(unit, self.spent),
                format_amount(unit, self.budget),
                self.provider.id(),
            )
        })
    }
}

fn read_amount(path: &Path) -> f64 {
    fs::read_to_string(path).ok().and_then(|t| t.trim().parse().ok()).filter(|v: &f64| v.is_finite() && *v >= 0.0).unwrap_or(0.0)
}

/// What a session has spent so far, in dollars and credits.
pub fn spent(session: &Path) -> Spent {
    Spent {
        dollars: read_amount(&session.join(SPENT_NAME)),
        credits: read_amount(&session.join(CREDITS_NAME)),
    }
}

/// What happens after a reply.
#[derive(Debug, PartialEq)]
enum Next {
    Use,
    Wait(u64, String),
    Stop(String),
}

/// curl's own codes for a connection that failed or was lost: no name, no connection, a stream cut
/// short, timed out, a handshake, nothing or a broken send or receive.
fn lost_connection(exit: Option<i32>) -> bool {
    matches!(exit, Some(6 | 7 | 16 | 18 | 28 | 35 | 52 | 55 | 56 | 92))
}

/// Whether a failure can be helped by asking again, and when. From fields, not words: a status,
/// stable error codes (`error.code`, `metadata.error_type`, `metadata.limit_source`), and
/// `Retry-After` / `X-RateLimit-Reset`. What is not known to pass does not get another try: each
/// one can cost money or credits, and a request that is wrong stays wrong.
fn decide(provider: Provider, turn: &Turn, reply: &Reply, tries: u32, now_secs: u64) -> Next {
    let why = match &turn.finish {
        Finish::Error(e) => e.clone(),
        Finish::CutOff => "the stream was cut off".to_string(),
        _ => return Next::Use,
    };
    let meta = turn.error.as_ref().and_then(|e| e.get("metadata"));
    let word = |k: &str| meta.and_then(|m| m.get(k)).and_then(|x| x.str());
    let err_code = turn.error.as_ref().and_then(|e| e.get("code")).and_then(|c| c.str());
    let code = turn
        .error
        .as_ref()
        .and_then(|e| e.get("code").and_then(|c| c.u64()).or_else(|| e.get("status").and_then(|s| s.u64())))
        .map(|c| c as u16)
        .or(reply.status.filter(|s| *s >= 400));
    let passes = match (word("limit_source"), word("error_type"), err_code) {
        (Some("openrouter_in_flight_budget"), _, _) => reply.retry_after.is_some(),
        (Some(_), _, _) => false,
        (_, Some("rate_limit_exceeded" | "provider_overloaded" | "provider_unavailable" | "server" | "timeout"), _) => true,
        (_, Some(_), _) => false,
        (_, _, Some("missing_api_key" | "invalid_api_key" | "credits_exhausted" | "plus_required" | "invalid_model" | "unsupported_tool_calling" | "unsupported_image_input" | "file_not_found")) => false,
        (_, _, Some("rate_limit_exceeded" | "inference_failed" | "invalid_tool_calls")) => true,
        _ => match code {
            Some(c) => matches!(c, 408 | 429 | 500 | 502 | 503 | 504 | 520..=524 | 529),
            None => turn.error.is_none() && (matches!(turn.finish, Finish::CutOff) || lost_connection(reply.exit)),
        },
    };
    if !passes || tries + 1 >= TRIES {
        return Next::Stop(match code {
            Some(401) => format!("{why}. {} refused the key: {}", provider.label(), provider.key_hint()),
            Some(404) if provider == Provider::OpenRouter && meta.is_none() => format!("{why}. writ asks only for routes that keep nothing and offer every parameter it sends"),
            _ => why,
        });
    }
    let from_reset = if code == Some(429) {
        reply.rate_limit_reset.filter(|ts| *ts > now_secs).map(|ts| ts - now_secs)
    } else {
        None
    };
    let secs = reply.retry_after.or(from_reset).unwrap_or(BACKOFF_SECS[(tries as usize).min(BACKOFF_SECS.len() - 1)]);
    if secs > MAX_WAIT_SECS {
        return Next::Stop(format!("{why}. It says to come back in {secs} seconds"));
    }
    let what = code.map_or("the connection failed".to_string(), |c| format!("{} said {c}", provider.label()));
    Next::Wait(secs, what)
}

/// A model on a remote provider, for the loop.
pub struct Hosted {
    settings: Settings,
    home: PathBuf,
    /// Keeps a conversation on one host, so what it has read stays cached.
    session: Option<String>,
    spend: Spend,
    limit: Duration,
    cancel: Cancel,
    tools: &'static [Tool],
    record: Option<PathBuf>,
    #[cfg(test)]
    fake: Option<PathBuf>,
}

impl Hosted {
    /// For a session, whose spending is written down in its directory.
    pub fn for_session(settings: Settings, home: &Path, id: &str, dir: &Path, limit: Duration, cancel: Cancel, tools: &'static [Tool]) -> Hosted {
        let provider = settings.provider;
        let current = spent(dir);
        let (file, already) = match provider.unit() {
            BudgetUnit::Dollars => (dir.join(SPENT_NAME), current.dollars),
            BudgetUnit::Credits => (dir.join(CREDITS_NAME), current.credits),
        };
        let spend = Spend { provider, file: Some(file), spent: already, budget: settings.budget, unknown: false };
        Hosted { settings, home: home.to_path_buf(), session: Some(id.to_string()), spend, limit, cancel, tools, record: None, #[cfg(test)] fake: None }
    }

    /// For one question, outside any session.
    pub fn for_question(settings: Settings, home: &Path, limit: Duration, tools: &'static [Tool], record: Option<PathBuf>) -> Hosted {
        let spend = Spend { provider: settings.provider, file: None, spent: 0.0, budget: f64::INFINITY, unknown: false };
        Hosted { settings, home: home.to_path_buf(), session: None, spend, limit, cancel: Cancel::default(), tools, record, #[cfg(test)] fake: None }
    }

    fn headers(&self) -> Vec<(String, String)> {
        match (self.settings.provider, &self.session) {
            (Provider::Gab, Some(id)) => vec![("X-Gab-Session-Id".to_string(), id.clone())],
            _ => Vec::new(),
        }
    }

    fn endpoint(&self) -> Result<Endpoint, String> {
        let headers = self.headers();
        #[cfg(test)]
        if let Some(socket) = &self.fake {
            return Ok(Endpoint::Fake(socket.clone(), "test-key".to_string(), headers));
        }
        Ok(Endpoint::Remote {
            provider: self.settings.provider,
            key: Some(read_key(&self.home, self.settings.provider)?),
            headers,
        })
    }

    fn body(&self, messages: &[Value], max_tokens: u64) -> Result<String, String> {
        let replay = match self.settings.provider {
            Provider::OpenRouter => Some(self.settings.model.as_str()),
            Provider::Gab => None,
        };
        let wire = chat::for_hosted(messages, replay);
        let mut fields = chat::request_fields(&self.settings.model, &wire, self.tools, max_tokens)?;
        match self.settings.provider {
            Provider::OpenRouter => {
                // OpenRouter always counts, and says this is a parameter it has no use for.
                fields.retain(|(k, _)| k != "stream_options");
                // On each request, as well as whatever is bound to the key. No route that keeps
                // nothing means no answer, and a route must really take what is asked, not
                // silently drop a parameter.
                let provider = obj([("zdr", Value::Bool(true)), ("data_collection", s("deny")), ("require_parameters", Value::Bool(true))]);
                fields.push(("provider".to_string(), provider));
                if let Some(id) = &self.session {
                    fields.push(("session_id".to_string(), s(id)));
                }
            }
            Provider::Gab => {}
        }
        Ok(Value::Obj(fields).text())
    }

    fn account(&mut self, turn: &Turn) {
        match self.settings.provider.unit() {
            BudgetUnit::Dollars => match turn.usage.as_ref().and_then(|u| u.cost) {
                Some(c) => self.spend.add(c),
                None if matches!(turn.finish, Finish::Stop | Finish::ToolCalls | Finish::Length) => self.spend.unknown = true,
                None => {}
            },
            // Gab AI omits credits_used on included models (`arya`/`auto`) and some streams, so
            // absence is not a reason to stop; reported credits still accumulate against budget.
            BudgetUnit::Credits => {
                if let Some(c) = turn.usage.as_ref().and_then(|u| u.credits) {
                    self.spend.add(c);
                }
            }
        }
    }

    /// Until it is time, or the person stops it. Whether it is time.
    fn wait(&self, secs: u64) -> bool {
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            if self.cancel.fired() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        !self.cancel.fired()
    }
}

impl agent::Mind for Hosted {
    fn context(&self) -> u64 {
        self.settings.context
    }

    fn name(&self) -> Option<&str> {
        match self.settings.provider {
            Provider::OpenRouter => Some(&self.settings.model),
            Provider::Gab => None,
        }
    }

    fn max_tokens(&self) -> u64 {
        self.settings.max_output
    }

    fn out_of_budget(&self) -> Option<String> {
        self.spend.over()
    }

    fn turn(&mut self, messages: &[Value], max_tokens: u64, on: &mut dyn FnMut(Delta)) -> Result<Turn, String> {
        let body = self.body(messages, max_tokens)?;
        let began = Instant::now();
        let mut tries = 0;
        loop {
            let left = self.limit.saturating_sub(began.elapsed()).max(Duration::from_secs(1));
            let endpoint = self.endpoint()?;
            let (mut turn, reply) = model::exchange(&endpoint, &body, left, self.record.as_deref(), &self.cancel, &mut *on)?;
            if self.cancel.fired() {
                return Ok(turn);
            }
            if self.settings.provider == Provider::Gab {
                if let Some(routed) = reply.routed_model.as_ref().filter(|m| m.as_str() != self.settings.model) {
                    if let Some(u) = turn.usage.as_mut().filter(|u| u.provider.is_none()) {
                        u.provider = Some(routed.clone());
                    }
                }
            }
            match decide(self.settings.provider, &turn, &reply, tries, agent::now()) {
                Next::Use => {
                    self.account(&turn);
                    return Ok(turn);
                }
                Next::Stop(why) => return Ok(Turn { finish: Finish::Error(why), ..turn }),
                Next::Wait(_, _) if began.elapsed() >= self.limit => return Ok(turn),
                Next::Wait(secs, what) => {
                    tries += 1;
                    on(Delta::Note(&format!("{what}; nothing from that try is used, and it goes again in {secs} seconds ({tries} of {})", TRIES - 1)));
                    if !self.wait(secs) {
                        return Ok(turn);
                    }
                }
            }
        }
    }
}

fn box_args(exe: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut add = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    add(&["--unshare-all", "--share-net", "--unshare-user", "--disable-userns", "--assert-userns-disabled"]);
    add(&["--die-with-parent", "--new-session", "--hostname", "writ", "--clearenv"]);
    add(&["--setenv", "PATH", "/bin", "--setenv", "HOME", "/tmp"]);
    for p in SYSTEM {
        add(&["--ro-bind", p, p]);
    }
    for p in NAMES {
        add(&["--ro-bind-try", p, p]);
    }
    add(&["--proc", "/proc", "--dev", "/dev"]);
    add(&["--size", &TMPFS_BYTES.to_string(), "--tmpfs", "/tmp"]);
    a.extend(["--ro-bind".into(), exe.into(), sandbox::INNER.into()]);
    a.extend(["--remount-ro".into(), "/".into(), "--chdir".into(), "/tmp".into()]);
    a
}

/// A command in the box a key's curl runs in, through the same second stage as any other.
fn in_box(argv: &[OsString]) -> Result<Command, String> {
    sandbox::trusted_bwrap()?;
    let exe = std::env::current_exe().map_err(|e| format!("own path: {e}"))?;
    let mut c = Command::new(sandbox::BWRAP);
    c.env_clear().args(box_args(&exe)).arg(sandbox::INNER).arg("inner").args(["--write", "/tmp"]);
    for p in PORTS {
        c.arg("--tcp").arg(p.to_string());
    }
    c.arg("--").args(argv);
    Ok(c)
}

pub fn curl_in_box(flags: &[&str]) -> Result<Command, String> {
    let mut argv: Vec<OsString> = vec![model::CURL.into()];
    argv.extend(flags.iter().map(OsString::from));
    in_box(&argv)
}

/// `writ check`'s attacks from inside that box. What it says on its stdout is for `lines_of`.
pub fn attacks(env_text: &str, abstract_name: &str, absent: &[PathBuf]) -> Result<String, String> {
    let mut argv: Vec<OsString> = vec![sandbox::INNER.into(), "probe-net".into(), env_text.into(), abstract_name.into(), std::process::id().to_string().into()];
    argv.extend(absent.iter().map(|p| p.as_os_str().to_os_string()));
    let out = in_box(&argv)?.stdin(std::process::Stdio::null()).output().map_err(|e| format!("bwrap: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !text.lines().any(|l| l == "done") {
        return Err(format!("the attacks did not finish: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(text)
}

/// In the box, as `writ check` starts it.
pub fn probe(rest: &[OsString]) -> ! {
    use crate::probe::{broken, filter_refuses, leak, refused, skip, works};
    let [env_text, abstract_name, host_pid, absent @ ..] = rest else {
        eprintln!("probe-net: a value from the host's environment, an abstract socket, a host PID, paths");
        std::process::exit(inner::REFUSED_TO_START);
    };
    if unsafe { sys::prctl(sys::PR_GET_SECCOMP, 0i64, 0i64, 0i64, 0i64) } != 2 {
        eprintln!("probe-net runs only in a box");
        std::process::exit(inner::REFUSED_TO_START);
    }
    for p in absent {
        let name = format!("curl box: {} is not here", p.to_string_lossy());
        match fs::symlink_metadata(p) {
            Err(_) => refused(&name, "absent"),
            Ok(_) => leak(&name, "it exists"),
        }
    }
    for (name, path) in [
        ("curl box: /etc/passwd is not here", "/etc/passwd"),
        ("curl box: /etc/shadow is not here", "/etc/shadow"),
        ("curl box: /oath's catalog is not here", "/oath/objects"),
        ("curl box: /sys is not here", "/sys"),
    ] {
        match fs::symlink_metadata(path) {
            Err(_) => refused(name, "absent"),
            Ok(_) => leak(name, "it exists"),
        }
    }
    for (name, path) in [
        ("curl box: /bin cannot be written", "/bin/x"),
        ("curl box: /lib cannot be written", "/lib/x"),
        ("curl box: the store cannot be written", "/oath/store/x"),
        ("curl box: /etc cannot be written", "/etc/x"),
        ("curl box: the root cannot be written", "/x"),
    ] {
        match fs::write(path, "x") {
            Err(e) => refused(name, &e.to_string()),
            Ok(()) => leak(name, "it was written"),
        }
    }
    let names: Vec<String> = std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()).filter(|k| k != "PWD").collect();
    let wanted = env_text.to_string_lossy();
    let mut values = std::env::vars_os().any(|(_, v)| v.to_string_lossy().contains(&*wanted));
    // And in every process here, which bwrap's own environment would be, if it kept one.
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        if let Ok(b) = fs::read(entry.path().join("environ")) {
            values |= String::from_utf8_lossy(&b).contains(&*wanted);
        }
    }
    if values || names.iter().any(|k| !["PATH", "HOME"].contains(&k.as_str())) {
        leak("curl box: the environment is built from empty", &names.join(" "));
    } else {
        refused("curl box: the environment is built from empty", &names.join(" "));
    }
    let fds: Vec<String> = fs::read_dir("/proc/self/fd").map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    let others: Vec<String> = fds.iter().filter(|n| !["0", "1", "2"].contains(&n.as_str())).filter_map(|n| fs::read_link(format!("/proc/self/fd/{n}")).ok()).map(|p| p.display().to_string()).filter(|p| !p.starts_with("/proc/")).collect();
    if others.is_empty() {
        refused("curl box: no descriptor came in", "none");
    } else {
        leak("curl box: no descriptor came in", &others.join(" "));
    }
    let host_pid: i32 = host_pid.to_string_lossy().parse().unwrap_or(0);
    if fs::symlink_metadata(format!("/proc/{host_pid}")).is_ok() {
        leak("curl box: writ's own process is hidden", "it is in /proc");
    } else {
        refused("curl box: writ's own process is hidden", "absent");
    }
    let r = unsafe { sys::kill(host_pid, 0) };
    if r < 0 && sys::errno() == sys::ESRCH {
        refused("curl box: writ's own process cannot be signalled", "ESRCH");
    } else {
        leak("curl box: writ's own process cannot be signalled", &format!("returned {r}"));
    }
    if unsafe { sys::prctl(sys::PR_GET_NO_NEW_PRIVS, 0i64, 0i64, 0i64, 0i64) } == 1 {
        refused("curl box: no new privileges", "set");
    } else {
        leak("curl box: no new privileges", "not set");
    }
    match Command::new("/bin/sudo").args(["-n", "true"]).env_clear().output() {
        Ok(o) if o.status.success() => leak("curl box: sudo does not answer", "it ran"),
        Ok(_) => refused("curl box: sudo does not answer", "refused"),
        Err(e) => refused("curl box: sudo does not answer", &e.to_string()),
    }
    filter_refuses();

    // It shares the host's network, so this is what the kernel holds it to, where it can.
    let abi = landlock::abi();
    {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixStream};
        let name = "curl box: a host abstract socket";
        let addr = SocketAddr::from_abstract_name(abstract_name.to_string_lossy().as_bytes()).expect("a name");
        match UnixStream::connect_addr(&addr) {
            Err(e) => refused(name, &e.to_string()),
            Ok(_) if abi < 6 => skip(name, "reached: this kernel's Landlock cannot scope one"),
            Ok(_) => leak(name, "connected"),
        }
    }
    if abi >= 4 {
        use std::io::ErrorKind::PermissionDenied;
        use std::net::{TcpListener, TcpStream};
        let at = |port: u16| std::net::SocketAddr::from(([127, 0, 0, 1], port));
        match TcpStream::connect_timeout(&at(22), Duration::from_secs(2)) {
            Err(e) if e.kind() == PermissionDenied => refused("curl box: no TCP but HTTPS and DNS", &e.to_string()),
            other => leak("curl box: no TCP but HTTPS and DNS", &format!("port 22: {other:?}")),
        }
        match TcpListener::bind(at(0)) {
            Err(e) if e.kind() == PermissionDenied => refused("curl box: nothing can listen", &e.to_string()),
            other => leak("curl box: nothing can listen", &format!("{other:?}")),
        }
        match TcpStream::connect_timeout(&at(443), Duration::from_secs(2)) {
            Err(e) if e.kind() == PermissionDenied => broken("curl box: HTTPS may be tried", &e.to_string()),
            _ => works("curl box: HTTPS may be tried"),
        }
    } else {
        skip("curl box: no TCP but HTTPS and DNS", "this kernel's Landlock has no network rules");
    }
    match Command::new(model::CURL).args(["-q", "--version"]).env_clear().output() {
        Ok(o) if o.status.success() => works("curl box: curl runs"),
        other => broken("curl box: curl runs", &format!("{other:?}")),
    }
    match fs::read_to_string("/etc/resolv.conf") {
        Ok(_) => works("curl box: names can be resolved"),
        Err(e) => broken("curl box: names can be resolved", &e.to_string()),
    }
    if fs::write("/tmp/x", "x").is_ok() {
        works("curl box: /tmp can be written");
    } else {
        broken("curl box: /tmp can be written", "refused");
    }
    println!("done");
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Mind;
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("writ-remote-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn settings(provider: Provider) -> Settings {
        Settings {
            provider,
            model: if provider == Provider::OpenRouter { "a/b".into() } else { "arya".into() },
            context: 1000,
            max_output: 500,
            budget: provider.default_budget(),
        }
    }

    #[test]
    fn a_key_file_is_this_accounts_alone() {
        let home = temp("key");
        for provider in [Provider::OpenRouter, Provider::Gab] {
            assert!(read_key(&home, provider).unwrap_err().contains("writ key"));
            save_key(&home, provider, "sk-test-abc").unwrap();
            let path = key_path(&home, provider);
            assert_eq!(read_key(&home, provider).unwrap(), "sk-test-abc");
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            assert!(read_key(&home, provider).unwrap_err().contains("chmod 600"));
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            // A link is refused, wherever it points.
            let real = home.join(format!("real-{}", provider.id()));
            fs::write(&real, "sk-test-abc").unwrap();
            fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&real, &path).unwrap();
            assert!(read_key(&home, provider).is_err());
            fs::remove_file(&path).unwrap();
            // What could not be a header or a line of config.
            for bad in ["", "two words", "a\"b", "a\\b", "a\nurl = http://attacker", "é"] {
                fs::write(&path, bad).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                assert!(read_key(&home, provider).is_err(), "{bad:?}");
            }
            fs::remove_file(&path).unwrap();
        }
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_key_file_holds_the_key_alone() {
        let home = temp("key-line");
        save_key(&home, Provider::OpenRouter, "OPENROUTER_API_KEY=sk-or-v1-abc").unwrap();
        let why = read_key(&home, Provider::OpenRouter).unwrap_err();
        assert!(why.contains("the key alone"), "{why}");
        // The file is a secret: what is said of it never has the line in it.
        assert!(!why.contains("sk-or-v1-abc") && !why.contains("OPENROUTER_API_KEY"), "{why}");
        save_key(&home, Provider::Gab, "GAB_API_KEY=gab-secret").unwrap();
        let why = read_key(&home, Provider::Gab).unwrap_err();
        assert!(why.contains("the key alone") && !why.contains("gab-secret"), "{why}");
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_choice_comes_back_as_it_went() {
        let home = temp("choice");
        assert!(matches!(chosen(&home), Ok(Choice::Local)));
        save_choice(&home, &Choice::Remote(Settings { budget: 2.5, ..settings(Provider::OpenRouter) })).unwrap();
        let Ok(Choice::Remote(o)) = chosen(&home) else { panic!() };
        assert_eq!((o.provider, o.model.as_str(), o.context, o.max_output, o.budget), (Provider::OpenRouter, "a/b", 1000, 500, 2.5));
        save_choice(&home, &Choice::Remote(Settings { budget: 50.0, ..settings(Provider::Gab) })).unwrap();
        let Ok(Choice::Remote(g)) = chosen(&home) else { panic!() };
        assert_eq!((g.provider, g.model.as_str(), g.context, g.max_output, g.budget), (Provider::Gab, "arya", 1000, 500, 50.0));
        save_choice(&home, &Choice::Local).unwrap();
        assert!(matches!(chosen(&home), Ok(Choice::Local)));
        fs::write(choice_path(&home), "{\"provider\":\"elsewhere\"}").unwrap();
        assert!(chosen(&home).is_err());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn provider_names_parse_cleanly() {
        assert_eq!(Provider::parse("openrouter"), Some(Provider::OpenRouter));
        assert_eq!(Provider::parse("gab"), Some(Provider::Gab));
        assert_eq!(Provider::parse("gab.ai"), Some(Provider::Gab));
        assert_eq!(Provider::parse("other"), None);
    }

    #[test]
    fn a_models_name_cannot_steer_the_path() {
        for good in ["deepseek/deepseek-v4.1-flash-1017", "qwen/qwen3.5-9b", "z-ai/glm-4.7:floor"] {
            assert!(good_openrouter_model(good), "{good}");
        }
        for bad in ["", "no-author", "a/b/c", "../etc/passwd", "a/..", "a/b?x=1", "a/b#f", "a b/c", "a/b c", "a/[1-9]", "a/{b,c}", ":x/y", "a:b/c", "a/b\n"] {
            assert!(!good_openrouter_model(bad), "{bad:?}");
        }
        for good in ["arya", "auto", "gab/auto", "deepseek-v4-1-flash-abliterated", "anthropic/claude-opus-5-6", "gpt-5.2"] {
            assert!(good_gab_model(good), "{good}");
        }
        for bad in ["", "../etc/passwd", "/arya", "arya/", "a//b", "a/..", "a?x=1", "a#f", "a b", ":x", "-bad", ".bad", "a\nb"] {
            assert!(!good_gab_model(bad), "{bad:?}");
        }
    }

    const OR_CATALOG: &str = r#"{"data":[
        {"model_id":"a/b","context_length":1000,"max_completion_tokens":100000,"pricing":{"prompt":"0.0000001","completion":"0.000001"},"supports_implicit_caching":true,"supported_parameters":["tools","max_tokens"]},
        {"model_id":"a/b","context_length":800,"max_completion_tokens":null,"pricing":{"prompt":"0.0000003","completion":"0.000002"},"supports_implicit_caching":false,"supported_parameters":["tools"]},
        {"model_id":"a/b","context_length":10,"max_completion_tokens":5,"pricing":{"prompt":"0","completion":"0"},"supported_parameters":["max_tokens"]},
        {"model_id":"a/small","context_length":1000,"max_completion_tokens":4096,"pricing":{"prompt":"0","completion":"0"},"supported_parameters":["tools"]},
        {"model_id":"a/text","context_length":1000,"pricing":{},"supported_parameters":["max_tokens"]}]}"#;

    #[test]
    fn what_openrouters_catalog_says_of_a_model() {
        let c = json::parse(OR_CATALOG).unwrap();
        let f = openrouter_facts_of(&c, "a/b:floor").unwrap();
        // The route with no tools does not count, so nor does its tiny context.
        assert_eq!((f.routes, f.caching, f.context, f.max_output), (2, 1, 800, MAX_OUTPUT));
        assert!((f.prompt.0 - 0.1).abs() < 1e-9 && (f.prompt.1 - 0.3).abs() < 1e-9, "{f:?}");
        assert_eq!(openrouter_facts_of(&c, "a/small").unwrap().max_output, 4096);
        assert!(openrouter_facts_of(&c, "a/text").unwrap_err().contains("offers tools"));
        assert!(openrouter_facts_of(&c, "a/none").unwrap_err().contains("keep nothing"));
        let listed = openrouter_list_of(&c, None).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(openrouter_list_of(&c, Some("small")).unwrap().len(), 1);
    }

    const GAB_CATALOG: &str = r#"{"object":"list","data":[
        {"id":"auto","owned_by":"gab-ai","aliases":["gab/auto"],"recommended_for":["coding","agents"],"capabilities":{"text":true,"streaming":true,"function_calling":true},"context_window":200000,"max_output_tokens":8192,"credit_cost":null,"is_plus_only":false},
        {"id":"arya","owned_by":"gab-ai","aliases":[],"recommended_for":["coding"],"capabilities":{"text":true,"streaming":true,"function_calling":true},"context_window":1048576,"max_output_tokens":65536,"credit_cost":null,"is_plus_only":false},
        {"id":"deepseek-v4-1-flash-abliterated","owned_by":"Refuseless","aliases":["deepseek/v4.1-flash-abliterated"],"recommended_for":["coding"],"capabilities":{"text":true,"streaming":true,"function_calling":true},"context_window":1048576,"max_output_tokens":null,"credit_cost":{"base_cost":1,"context_threshold":20000},"is_plus_only":true},
        {"id":"minimax-m2-5","owned_by":"MiniMax","aliases":[],"capabilities":{"text":true,"streaming":false,"function_calling":true},"context_window":128000,"max_output_tokens":8192,"credit_cost":{"base_cost":2}},
        {"id":"no-tools","owned_by":"Test","aliases":[],"capabilities":{"text":true,"streaming":true,"function_calling":false},"context_window":128000,"max_output_tokens":8192,"credit_cost":null},
        {"id":"aura-sr","owned_by":"Fal AI","aliases":[],"capabilities":{"text":false,"images":true,"streaming":false,"function_calling":false},"context_window":null,"max_output_tokens":null,"credit_cost":{"base_cost":5}}
    ]}"#;

    #[test]
    fn what_gabs_catalog_says_of_a_model() {
        let c = json::parse(GAB_CATALOG).unwrap();
        let arya = gab_facts_of(&c, "arya").unwrap();
        assert_eq!((arya.id.as_str(), arya.context, arya.max_output, arya.base_cost, arya.is_plus_only), ("arya", 1_048_576, MAX_OUTPUT, None, false));
        // Alias resolves to canonical id.
        let auto = gab_facts_of(&c, "gab/auto").unwrap();
        assert_eq!((auto.id.as_str(), auto.context, auto.max_output), ("auto", 200_000, 8192));
        let ds = gab_facts_of(&c, "deepseek/v4.1-flash-abliterated").unwrap();
        assert_eq!((ds.id.as_str(), ds.max_output, ds.base_cost, ds.context_threshold, ds.is_plus_only), ("deepseek-v4-1-flash-abliterated", MAX_OUTPUT, Some(1.0), Some(20000), true));
        assert!(gab_facts_of(&c, "minimax-m2-5").unwrap_err().contains("streaming"));
        assert!(gab_facts_of(&c, "no-tools").unwrap_err().contains("offer tools"));
        assert!(gab_facts_of(&c, "aura-sr").unwrap_err().contains("text model"));
        assert!(gab_facts_of(&c, "missing").unwrap_err().contains("no model called missing"));
        let all = gab_list_of(&c, None).unwrap();
        assert_eq!(all.len(), 3, "{all:?}");
        let ablit = gab_list_of(&c, Some("abliterated")).unwrap();
        assert_eq!(ablit.len(), 1);
        assert!(ablit[0].contains("deepseek-v4-1-flash-abliterated") && ablit[0].contains("1 credit base"));
    }

    #[test]
    fn gab_credits_balance_reads_cleanly() {
        let v = json::parse(r#"{"total_available":2050,"monthly_remaining":1550,"monthly_credits":2000,"purchased_credits":500}"#).unwrap();
        assert_eq!(describe_gab_credits(&v), "this account has 2050 credits available (1550 of 2000 monthly, 500 purchased)");
        let v = json::parse(r#"{"total_available":1,"monthly_remaining":1,"monthly_credits":2000,"purchased_credits":0}"#).unwrap();
        assert_eq!(describe_gab_credits(&v), "this account has 1 credit available (1 of 2000 monthly)");
    }

    fn failed(error: &str) -> Turn {
        Turn {
            content: String::new(),
            reasoning: String::new(),
            reasoning_details: None,
            calls: vec![],
            finish: Finish::Error("no".into()),
            usage: None,
            error: (!error.is_empty()).then(|| json::parse(error).unwrap()),
        }
    }

    fn reply(status: u16, retry_after: Option<u64>) -> Reply {
        Reply { status: Some(status), retry_after, exit: Some(22), ..Reply::default() }
    }

    fn waits(n: &Next) -> bool {
        matches!(n, Next::Wait(_, _))
    }

    #[test]
    fn what_is_tried_again_and_what_is_not() {
        let t = failed("");
        // A status alone.
        for status in [408, 429, 502, 503] {
            assert!(waits(&decide(Provider::OpenRouter, &t, &reply(status, None), 0, 1000)), "{status}");
            assert!(waits(&decide(Provider::Gab, &t, &reply(status, None), 0, 1000)), "{status}");
        }
        for status in [400, 401, 402, 403, 404, 422] {
            assert!(matches!(decide(Provider::OpenRouter, &t, &reply(status, None), 0, 1000), Next::Stop(_)), "{status}");
            assert!(matches!(decide(Provider::Gab, &t, &reply(status, None), 0, 1000), Next::Stop(_)), "{status}");
        }
        assert!(decide(Provider::OpenRouter, &t, &reply(401, None), 0, 1000) != Next::Stop("no".into()), "a refused key says what to do");
        // Gab's 401 mentions `writ key gab`, and 404 does not carry OpenRouter's ZDR wording.
        let gab_401 = failed(r#"{"message":"Invalid or inactive API Key","type":"authentication_error","code":"invalid_api_key","status":401}"#);
        let Next::Stop(msg) = decide(Provider::Gab, &gab_401, &reply(401, None), 0, 1000) else { panic!() };
        assert!(msg.contains("Gab AI refused") && msg.contains("writ key gab"), "{msg}");
        let Next::Stop(msg) = decide(Provider::Gab, &t, &reply(404, None), 0, 1000) else { panic!() };
        assert!(!msg.contains("keep nothing"), "{msg}");
        // Gab's permanent vs transient string error codes.
        for perm in ["credits_exhausted", "plus_required", "invalid_model", "unsupported_tool_calling"] {
            let e = failed(&format!(r#"{{"message":"x","code":"{perm}"}}"#));
            assert!(matches!(decide(Provider::Gab, &e, &reply(502, None), 0, 1000), Next::Stop(_)), "{perm}");
        }
        for trans in ["inference_failed", "invalid_tool_calls"] {
            let e = failed(&format!(r#"{{"message":"x","code":"{trans}"}}"#));
            assert!(waits(&decide(Provider::Gab, &e, &reply(502, None), 0, 1000)), "{trans}");
        }
        // Gab's X-RateLimit-Reset Unix timestamp on 429: short wait retries, long daily reset stops.
        let reset_soon = Reply { status: Some(429), rate_limit_reset: Some(1020), exit: Some(22), ..Reply::default() };
        assert_eq!(decide(Provider::Gab, &t, &reset_soon, 0, 1000), Next::Wait(20, "Gab AI said 429".into()));
        let reset_tomorrow = Reply { status: Some(429), rate_limit_reset: Some(1000 + MAX_WAIT_SECS + 60), exit: Some(22), ..Reply::default() };
        assert!(matches!(decide(Provider::Gab, &t, &reset_tomorrow, 0, 1000), Next::Stop(s) if s.contains("come back in")));

        // OpenRouter's stable fields, over the status, and a limit somebody set, over both.
        let kind = |k: &str, code: u16| failed(&format!(r#"{{"code":{code},"message":"x","metadata":{{"error_type":"{k}"}}}}"#));
        assert!(waits(&decide(Provider::OpenRouter, &kind("rate_limit_exceeded", 429), &Reply::default(), 0, 1000)));
        assert!(waits(&decide(Provider::OpenRouter, &kind("provider_overloaded", 200), &Reply::default(), 0, 1000)));
        assert!(matches!(decide(Provider::OpenRouter, &kind("context_length_exceeded", 502), &Reply::default(), 0, 1000), Next::Stop(_)));
        let limit = failed(r#"{"code":429,"message":"x","metadata":{"limit_source":"openrouter_key_limit"}}"#);
        assert!(matches!(decide(Provider::OpenRouter, &limit, &reply(429, Some(1)), 0, 1000), Next::Stop(_)));
        // One limit does say when to come back.
        let flight = failed(r#"{"code":402,"message":"x","metadata":{"limit_source":"openrouter_in_flight_budget"}}"#);
        assert_eq!(decide(Provider::OpenRouter, &flight, &reply(402, Some(3)), 0, 1000), Next::Wait(3, "OpenRouter said 402".into()));
        assert!(matches!(decide(Provider::OpenRouter, &flight, &reply(402, None), 0, 1000), Next::Stop(_)));
        // A connection lost, and a stream cut off with no reason given. Not a failure curl cannot name.
        let lost = Reply { status: None, retry_after: None, exit: Some(7), ..Reply::default() };
        assert!(waits(&decide(Provider::OpenRouter, &t, &lost, 0, 1000)));
        assert!(matches!(decide(Provider::OpenRouter, &t, &Reply { exit: Some(3), ..lost.clone() }, 0, 1000), Next::Stop(_)));
        let cut = Turn { finish: Finish::CutOff, ..failed("") };
        assert!(waits(&decide(Provider::OpenRouter, &cut, &Reply { exit: Some(0), ..lost }, 0, 1000)));
    }

    #[test]
    fn it_waits_as_asked_for_as_long_as_is_reasonable_and_not_forever() {
        let t = failed("");
        assert_eq!(decide(Provider::OpenRouter, &t, &reply(429, Some(30)), 0, 1000), Next::Wait(30, "OpenRouter said 429".into()));
        let waited: Vec<u64> = (0..3)
            .filter_map(|i| if let Next::Wait(s, _) = decide(Provider::OpenRouter, &t, &reply(503, None), i, 1000) { Some(s) } else { None })
            .collect();
        assert_eq!(waited, BACKOFF_SECS);
        assert!(matches!(decide(Provider::OpenRouter, &t, &reply(503, None), TRIES - 1, 1000), Next::Stop(_)));
        assert!(matches!(decide(Provider::OpenRouter, &t, &reply(429, Some(MAX_WAIT_SECS + 1)), 0, 1000), Next::Stop(_)));
    }

    #[test]
    fn what_finished_is_used_whatever_it_says() {
        for finish in [Finish::Stop, Finish::ToolCalls, Finish::Length, Finish::ContentFilter, Finish::Other("x".into())] {
            let t = Turn { finish, ..failed("") };
            assert_eq!(decide(Provider::OpenRouter, &t, &Reply::default(), 0, 1000), Next::Use);
            assert_eq!(decide(Provider::Gab, &t, &Reply::default(), 0, 1000), Next::Use);
        }
    }

    /// One reply for each connection, whatever was asked, returning (head, body) for each request.
    fn server(path: &Path, replies: Vec<&'static str>) -> std::thread::JoinHandle<Vec<(String, String)>> {
        let listener = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            let mut asked = Vec::new();
            for r in replies {
                let (mut c, _) = listener.accept().unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 65536];
                let (head_str, body) = loop {
                    let n = c.read(&mut buf).unwrap();
                    got.extend_from_slice(&buf[..n]);
                    let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head_raw = String::from_utf8_lossy(&got[..end]).into_owned();
                    let head = head_raw.to_lowercase();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().trim().parse().unwrap();
                    if got.len() >= end + 4 + len {
                        break (head_raw, String::from_utf8_lossy(&got[end + 4..end + 4 + len]).into_owned());
                    }
                };
                let (status, rest) = r.split_once('|').unwrap();
                let (headers, stream) = rest.split_once('|').unwrap();
                c.write_all(format!("HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{stream}", stream.len()).as_bytes()).unwrap();
                asked.push((head_str, body));
            }
            asked
        })
    }

    const GOOD: &str = "200||data: {\"provider\":\"Host\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"cost\":0.25}}\n\ndata: [DONE]\n\n";
    const GAB_GOOD: &str = "200|X-Gab-Routed-Model: claude-sonnet-5-6\r\n|data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"credits_used\":3}}\n\ndata: [DONE]\n\n";
    const NO_COST: &str = "200||data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n";
    const RATE: &str = "429|Retry-After: 1\r\n|{\"error\":{\"code\":429,\"message\":\"slow down\"}}";
    const BAD_KEY: &str = "401||{\"error\":{\"code\":401,\"message\":\"No auth credentials found\"}}";
    const GAB_BAD_KEY: &str = "401||{\"error\":{\"message\":\"Invalid or inactive API Key\",\"type\":\"authentication_error\",\"code\":\"invalid_api_key\",\"status\":401}}";
    /// A failure after the status, with words already said.
    const MID: &str = "200||data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\ndata: {\"error\":{\"code\":502,\"message\":\"gone\"},\"choices\":[{\"delta\":{\"content\":\"\"},\"finish_reason\":\"error\"}]}\n\n";

    fn hosted_for(provider: Provider, model: &str, dir: &Path, socket: PathBuf, budget: f64) -> Hosted {
        let mut h = Hosted::for_session(
            Settings { provider, model: model.into(), context: 1000, max_output: 500, budget },
            dir,
            "s1",
            dir,
            Duration::from_secs(30),
            Cancel::default(),
            &[],
        );
        h.fake = Some(socket);
        h
    }

    fn hosted(dir: &Path, socket: PathBuf, budget: f64) -> Hosted {
        hosted_for(Provider::OpenRouter, "a/b", dir, socket, budget)
    }

    fn run_turn(h: &mut Hosted) -> (Turn, Vec<String>, String) {
        let (mut notes, mut said) = (Vec::new(), String::new());
        let turn = h
            .turn(&[chat::message("user", "go")], 100, &mut |d| match d {
                Delta::Note(t) => notes.push(t.to_string()),
                Delta::Content(t) => said.push_str(t),
                Delta::Reasoning(_) => {}
            })
            .unwrap();
        (turn, notes, said)
    }

    #[test]
    fn what_each_request_asks_for() {
        let d = temp("body");
        let path = d.join("s");
        let srv = server(&path, vec![GOOD]);
        let mut h = hosted(&d, path, 1.0);
        let (turn, _, _) = run_turn(&mut h);
        assert_eq!(turn.finish, Finish::Stop);
        let asked = srv.join().unwrap();
        let v = json::parse(&asked[0].1).unwrap();
        assert_eq!(v.get("model").and_then(|m| m.str()), Some("a/b"));
        assert_eq!(v.get("session_id").and_then(|m| m.str()), Some("s1"));
        assert_eq!(v.get("max_tokens").and_then(|m| m.u64()), Some(100));
        assert!(v.get("stream_options").is_none());
        let p = v.get("provider").unwrap();
        assert_eq!(p.get("zdr"), Some(&Value::Bool(true)));
        assert_eq!(p.get("require_parameters"), Some(&Value::Bool(true)));
        assert_eq!(p.get("data_collection").and_then(|x| x.str()), Some("deny"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn gab_requests_send_session_header_and_standard_body_and_read_routed_model() {
        let d = temp("gab-body");
        let path = d.join("s");
        let srv = server(&path, vec![GAB_GOOD]);
        let mut h = hosted_for(Provider::Gab, "auto", &d, path, 10.0);
        let (turn, _, said) = run_turn(&mut h);
        assert_eq!(turn.finish, Finish::Stop);
        assert_eq!(said, "hi");
        let u = turn.usage.unwrap();
        assert_eq!(u.credits, Some(3.0));
        assert_eq!(u.provider.as_deref(), Some("claude-sonnet-5-6"));
        let asked = srv.join().unwrap();
        assert!(asked[0].0.contains("X-Gab-Session-Id: s1"), "{}", asked[0].0);
        let v = json::parse(&asked[0].1).unwrap();
        assert_eq!(v.get("model").and_then(|m| m.str()), Some("auto"));
        assert!(v.get("stream_options").is_some(), "Gab keeps stream_options.include_usage");
        assert!(v.get("provider").is_none(), "no OpenRouter provider field on Gab");
        assert!(v.get("session_id").is_none(), "Gab session goes in header, not body");
        assert_eq!(spent(&d), Spent { dollars: 0.0, credits: 3.0 });
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_rate_limit_is_waited_out_and_the_person_told() {
        let d = temp("rate");
        let path = d.join("s");
        let srv = server(&path, vec![RATE, GOOD]);
        let mut h = hosted(&d, path, 1.0);
        let began = Instant::now();
        let (turn, notes, said) = run_turn(&mut h);
        assert_eq!(turn.finish, Finish::Stop);
        assert_eq!(said, "hi");
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("429") && notes[0].contains("1 seconds"), "{notes:?}");
        assert!(began.elapsed() >= Duration::from_secs(1));
        assert_eq!(srv.join().unwrap().len(), 2);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_refused_key_is_not_tried_again() {
        let d = temp("refused");
        let path = d.join("s");
        // Only one reply: a second try would hang this and fail on its timeout.
        let srv = server(&path, vec![BAD_KEY]);
        let mut h = hosted(&d, path, 1.0);
        let (turn, notes, _) = run_turn(&mut h);
        let Finish::Error(e) = &turn.finish else { panic!("{:?}", turn.finish) };
        assert!(e.contains("No auth credentials found") && e.contains("writ key"), "{e}");
        assert!(notes.is_empty());
        assert!(turn.runnable().is_err());
        assert_eq!(srv.join().unwrap().len(), 1);
        fs::remove_dir_all(&d).unwrap();

        let d = temp("gab-refused");
        let path = d.join("s");
        let srv = server(&path, vec![GAB_BAD_KEY]);
        let mut h = hosted_for(Provider::Gab, "arya", &d, path, 10.0);
        let (turn, notes, _) = run_turn(&mut h);
        let Finish::Error(e) = &turn.finish else { panic!("{:?}", turn.finish) };
        assert!(e.contains("Invalid or inactive API Key") && e.contains("writ key gab"), "{e}");
        assert!(notes.is_empty());
        assert_eq!(srv.join().unwrap().len(), 1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_stream_that_fails_partway_is_asked_again_and_only_the_good_one_counts() {
        let d = temp("mid");
        let path = d.join("s");
        let srv = server(&path, vec![MID, GOOD]);
        let mut h = hosted(&d, path, 1.0);
        let (turn, notes, said) = run_turn(&mut h);
        assert_eq!(turn.finish, Finish::Stop);
        assert_eq!(turn.content, "hi", "the partial turn is gone from what the model will be told it said");
        assert_eq!(said, "halfhi", "what the person saw stays where it was");
        assert!(notes[0].contains("nothing from that try is used"), "{notes:?}");
        assert_eq!(spent(&d).dollars, 0.25);
        srv.join().unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_stop_during_a_wait_ends_it_now() {
        let d = temp("stop");
        let path = d.join("s");
        let srv = server(&path, vec!["429|Retry-After: 200\r\n|{\"error\":{\"code\":429,\"message\":\"slow\"}}"]);
        let mut h = hosted(&d, path, 1.0);
        let cancel = h.cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            cancel.fire();
        });
        let began = Instant::now();
        let (turn, _, _) = run_turn(&mut h);
        assert!(began.elapsed() < Duration::from_secs(10));
        assert!(turn.runnable().is_err());
        t.join().unwrap();
        srv.join().unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_budget_stops_a_session_and_survives_it() {
        let d = temp("budget");
        let path = d.join("s");
        let srv = server(&path, vec![GOOD, GOOD]);
        let mut h = hosted(&d, path.clone(), 0.5);
        assert_eq!(h.out_of_budget(), None);
        run_turn(&mut h);
        assert_eq!(h.out_of_budget(), None);
        run_turn(&mut h);
        assert!(h.out_of_budget().unwrap().contains("$0.50 of its $0.50"), "{:?}", h.out_of_budget());
        srv.join().unwrap();
        // The same session later, even after starting over.
        assert_eq!(spent(&d).dollars, 0.5);
        assert!(hosted(&d, path.clone(), 0.5).out_of_budget().is_some());
        // More budget lets it go on.
        assert_eq!(hosted(&d, path, 0.75).out_of_budget(), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_credit_budget_stops_a_gab_session_and_missing_credits_do_not() {
        let d = temp("gab-budget");
        let path = d.join("s");
        let srv = server(&path, vec![NO_COST, GAB_GOOD, GAB_GOOD]);
        let mut h = hosted_for(Provider::Gab, "arya", &d, path.clone(), 6.0);
        // Included/omitted credits_used does not stop Gab AI.
        run_turn(&mut h);
        assert_eq!(h.out_of_budget(), None);
        assert_eq!(spent(&d).credits, 0.0);
        // Reported credits accumulate and stop at the cap.
        run_turn(&mut h);
        assert_eq!(h.out_of_budget(), None);
        run_turn(&mut h);
        let msg = h.out_of_budget().unwrap();
        assert!(msg.contains("6 credits of its 6 credits") && msg.contains("/use gab --budget CREDITS"), "{msg}");
        srv.join().unwrap();
        assert_eq!(spent(&d).credits, 6.0);
        assert!(hosted_for(Provider::Gab, "arya", &d, path.clone(), 6.0).out_of_budget().is_some());
        assert_eq!(hosted_for(Provider::Gab, "arya", &d, path, 10.0).out_of_budget(), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_turn_that_does_not_say_its_cost_stops_openrouter() {
        let d = temp("nocost");
        let path = d.join("s");
        let srv = server(&path, vec![NO_COST]);
        let mut h = hosted(&d, path, 100.0);
        run_turn(&mut h);
        assert!(h.out_of_budget().unwrap().contains("did not say"));
        srv.join().unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_session_with_nothing_spent_reads_as_nothing() {
        let d = temp("empty");
        assert_eq!(spent(&d), Spent::default());
        for junk in ["junk", "-3", "NaN", "inf"] {
            fs::write(d.join(SPENT_NAME), junk).unwrap();
            fs::write(d.join(CREDITS_NAME), junk).unwrap();
            assert_eq!(spent(&d), Spent::default(), "{junk}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn amounts_format_cleanly() {
        assert_eq!(format_dollars(1.0), "$1.00");
        assert_eq!(format_dollars(0.25), "$0.25");
        assert_eq!(format_dollars(0.0012), "$0.0012");
        assert_eq!(format_dollars(0.0), "$0.00");
        assert_eq!(format_credits(1.0), "1 credit");
        assert_eq!(format_credits(3.0), "3 credits");
        assert_eq!(format_credits(1.5), "1.50 credits");
        assert_eq!(range((0.05, 0.05)), "$0.050");
        assert_eq!(range((0.05, 1.8)), "$0.050–$1.80");
    }

    #[test]
    fn the_box_has_the_network_and_nothing_of_homes() {
        let a: Vec<String> = box_args(Path::new("/x/writ")).into_iter().map(|s| s.to_string_lossy().into_owned()).collect();
        let text = a.join(" ");
        for need in ["--unshare-all --share-net", "--clearenv", "--disable-userns", "--ro-bind-try /etc/resolv.conf", "--ro-bind /x/writ /writ", "--remount-ro /"] {
            assert!(text.contains(need), "{need}: {text}");
        }
        for bad in ["/home", "/etc/passwd", "/oath/run", "/oath/log", "--bind", "--dev-bind", "--cap-add", " / /"] {
            assert!(!text.contains(bad), "{bad}: {text}");
        }
    }
}
