//! フック: できごとが起きたときに、設定に書いたプログラムを起動するか、HTTP で JSON を送る。
//!
//! - 動かすのは別のスレッド。遅くても失敗しても、聞き取りは止めない。やり直さない
//! - フックごとに、回数の上限、間隔、待ち行列、打ち切りの時間、有効の印を持つ
//! - run のフックは、標準出力の JSON を次のできごととして流せる（emit）。つなげる段数には上限がある
//! - 動いた結果もできごとになる（started / delivered / failed / limited）。
//!   結果で動くフックの結果は、できごとにしない（失敗が失敗を呼ばないように）
//!
//! 記録は保存先の hooks.jsonl。回数の上限はこの記録から数えるので、起動し直しても続く。

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use umayado_core::config::HookConfig;

use crate::{localtime, wakeio};

/// JSON の形の版。項目を足すだけなら変えない。
pub const VERSION: u32 = 1;

/// 結果のできごと。
const RESULTS: [&str; 4] = ["started", "delivered", "failed", "limited"];

/// 組み込みのできごと（結果のできごとを除く）。
const BUILTIN: [&str; 14] = [
    "ready",
    "stopping",
    "mic_lost",
    "mic_back",
    "paused",
    "resumed",
    "audio_lost",
    "heartbeat",
    "wake",
    "near",
    "speech_start",
    "name_only",
    "utterance",
    "transcript",
];

/// 本体の中の書き起こしの名前。
pub const DICTATION: &str = "dictation";

/// emit でつなげる段数の上限。
const MAX_DEPTH: u8 = 4;
/// フックの標準出力の上限 [バイト]。
const MAX_OUTPUT: u64 = 64 * 1024;
/// 有効の印の期限は、これより先を認めない [秒]。壊れた印で動き続けないため。
const MAX_AHEAD_S: u64 = 3600;

#[derive(Debug, Clone)]
struct Event {
    name: String,
    body: Map<String, Value>,
    depth: u8,
    /// 結果のできごとか。
    result: bool,
}

/// 有効の印の期限。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Until {
    At(SystemTime),
    Forever,
}

/// この本体の中で動く仕事（書き起こし）。できごとの中身を受け取り、JSON の文字を返す。
pub type Worker = Arc<dyn Fn(&Value) -> Result<String> + Send + Sync>;

struct Def {
    cfg: HookConfig,
    worker: Option<Worker>,
    switch: Option<PathBuf>,
    seen: Option<Until>,
    /// 直近 1 時間に動かした時刻（失敗を含む）。
    starts: VecDeque<SystemTime>,
    running: bool,
    pending: VecDeque<Event>,
}

struct Done {
    hook: usize,
    event: Event,
    seconds: f64,
    result: Result<String>,
}

pub struct Hooks {
    defs: Vec<Def>,
    log: PathBuf,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    muted_until: Option<Instant>,
}

fn unix(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// 有効の印を読む。ない、期限切れ、読めない、のどれかなら None。
fn enabled_until(switch: &Path, now: SystemTime) -> Option<Until> {
    let s = std::fs::read_to_string(switch).ok()?;
    if s.trim() == "forever" {
        return Some(Until::Forever);
    }
    let until = UNIX_EPOCH.checked_add(Duration::from_secs(s.trim().parse().ok()?))?;
    let left = until.duration_since(now).ok()?;
    (!left.is_zero() && left.as_secs() <= MAX_AHEAD_S).then_some(Until::At(until))
}

fn is_ident(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// 設定の間違いを、動かす前に見つける。
fn check(cfgs: &[HookConfig]) -> Result<()> {
    for (i, c) in cfgs.iter().enumerate() {
        let n = &c.name;
        if n.is_empty() || cfgs[..i].iter().any(|d| d.name == *n) {
            bail!("[[hook]] の name がないか、重なっている: 「{n}」");
        }
        if c.on.is_empty() {
            bail!("フック「{n}」の on が空");
        }
        for e in &c.on {
            let known = BUILTIN.contains(&e.as_str())
                || RESULTS.contains(&e.as_str())
                || cfgs.iter().any(|d| d.emit == *e);
            if !known {
                bail!("フック「{n}」の on に、知らないできごとがある: {e}");
            }
        }
        for f in &c.from {
            if f != DICTATION && !cfgs.iter().any(|d| d.name == *f) {
                bail!("フック「{n}」の from に、ないフックの名前がある: {f}");
            }
        }
        if c.run.is_empty() == c.post.is_empty() {
            bail!("フック「{n}」には、run か post のどちらか一方を書く");
        }
        if !c.post.is_empty() {
            split_url(&c.post).with_context(|| format!("フック「{n}」"))?;
        }
        if !c.emit.is_empty()
            && (c.run.is_empty()
                || !is_ident(&c.emit)
                || RESULTS.contains(&c.emit.as_str())
                || (BUILTIN.contains(&c.emit.as_str()) && c.emit != "transcript"))
        {
            bail!(
                "フック「{n}」の emit は、run のときだけ、transcript か自分で決めた英小文字の名前にする: {}",
                c.emit
            );
        }
        if !(c.timeout_s > 0.0 && c.timeout_s <= 600.0) {
            bail!("フック「{n}」の timeout_s は 0 より大きく 600 以下");
        }
        for v in [c.min_interval_s, c.min_speech_s, c.mute_s] {
            if !(0.0..=3600.0).contains(&v) {
                bail!("フック「{n}」の秒数が 0〜3600 の外");
            }
        }
        if c.switch.contains('/') || c.switch.starts_with('.') {
            bail!("フック「{n}」の switch はファイル名だけを書く");
        }
    }
    Ok(())
}

impl Hooks {
    pub fn new(cfgs: &[HookConfig], out_dir: &Path) -> Result<Self> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        Self::with_runtime_dir(cfgs, out_dir, dir.as_deref())
    }

    fn with_runtime_dir(cfgs: &[HookConfig], out_dir: &Path, dir: Option<&Path>) -> Result<Self> {
        check(cfgs)?;
        let log = out_dir.join("hooks.jsonl");
        let mut defs = Vec::new();
        for c in cfgs.iter().filter(|c| c.enabled) {
            let switch = if c.switch.is_empty() {
                None
            } else {
                let d = dir.context("XDG_RUNTIME_DIR がない（有効の印の置き場所が決まらない）")?;
                Some(d.join(&c.switch))
            };
            defs.push(Def {
                cfg: c.clone(),
                worker: None,
                switch,
                seen: None,
                starts: VecDeque::new(),
                running: false,
                pending: VecDeque::new(),
            });
        }
        if let Ok(s) = std::fs::read_to_string(&log) {
            // 途中で切れた行などは読み飛ばす。
            for v in s
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            {
                if v["result"] == json!("started")
                    && let Some(t) = v["unix"].as_f64()
                    && let Some(d) = defs.iter_mut().find(|d| v["hook"] == json!(d.cfg.name))
                {
                    d.starts
                        .push_back(UNIX_EPOCH + Duration::from_secs_f64(t.clamp(0.0, 1e11)));
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        Ok(Self {
            defs,
            log,
            tx,
            rx,
            muted_until: None,
        })
    }

    /// 本体の中の書き起こしを、「dictation」という名前のフックとして足す。
    /// 遅くても失敗しても聞き取りは止めない。結果は transcript として流れる。
    pub fn add_dictation(&mut self, worker: Worker) -> Result<()> {
        if self.defs.iter().any(|d| d.cfg.name == DICTATION) {
            bail!("書き起こしを使うときは、フックの名前に {DICTATION} を使えない");
        }
        self.defs.push(Def {
            cfg: HookConfig {
                name: DICTATION.into(),
                on: vec!["utterance".into()],
                emit: "transcript".into(),
                ..Default::default()
            },
            worker: Some(worker),
            switch: None,
            seen: None,
            starts: VecDeque::new(),
            running: false,
            pending: VecDeque::new(),
        });
        Ok(())
    }

    /// 起動時に見せる、フックの一覧。
    pub fn describe(&self) -> Vec<String> {
        self.defs
            .iter()
            .map(|d| {
                let c = &d.cfg;
                format!("フック {}: {} で動く", c.name, c.on.join("、"))
            })
            .collect()
    }

    /// 鳴らした音に自分で反応しないための、休みの間か。
    pub fn is_muted(&self) -> bool {
        self.muted_until.is_some_and(|t| Instant::now() < t)
    }

    /// できごとを知らせる。`body` は、そのできごとの中身。
    pub fn fire(&mut self, name: &str, now: SystemTime, body: Value) {
        let Value::Object(body) = body else {
            return;
        };
        self.dispatch(
            Event {
                name: name.to_string(),
                body,
                depth: 0,
                result: false,
            },
            now,
        );
    }

    /// 終わったフックの後始末と、印の切り替わりの表示。こまめに呼ぶ。
    pub fn poll(&mut self, now: SystemTime) {
        while let Ok(d) = self.rx.try_recv() {
            self.complete(d, now);
        }
    }

    /// 有効の印の切り替わりを見て、表示する。
    pub fn poll_switches(&mut self, now: SystemTime, first: bool) {
        for d in &mut self.defs {
            let Some(p) = &d.switch else { continue };
            let until = enabled_until(p, now);
            if until == d.seen && !first {
                continue;
            }
            d.seen = until;
            let state = match until {
                Some(Until::At(t)) => format!("有効（{} まで）", &localtime::hms(t)[..8]),
                Some(Until::Forever) => "有効（止めるまでずっと）".to_string(),
                None => "無効".to_string(),
            };
            println!("{} [{}] {state}", localtime::hms(now), d.cfg.name);
        }
    }

    fn busy(&self) -> bool {
        self.defs.iter().any(|d| d.running || !d.pending.is_empty())
    }

    /// 動いているものが終わるまで、`limit` まで待つ。
    pub fn finish(&mut self, limit: Duration) {
        let end = Instant::now() + limit;
        while self.busy() {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(d) => self.complete(d, SystemTime::now()),
                Err(_) => {
                    println!("終わらないフックがあるので、待たずに終わる");
                    return;
                }
            }
        }
    }

    fn write(&self, now: SystemTime, hook: &str, ev: &Event, result: &str, more: Value) {
        let mut line = json!({
            "ts": localtime::iso(now), "unix": unix(now), "hook": hook, "event": ev.name,
            "callID": ev.body.get("callID"), "clip": ev.body.get("clip"), "result": result,
        });
        if let (Value::Object(l), Value::Object(m)) = (&mut line, more) {
            l.extend(m);
        }
        let r = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .and_then(|mut f| writeln!(f, "{line}"));
        if let Err(e) = r {
            eprintln!("警告: フックの記録に失敗: {e}");
        }
    }

    /// フックの結果を、できごととして知らせる。
    fn report(&mut self, hook: usize, name: &str, cause: &Event, more: Value, now: SystemTime) {
        if cause.result {
            return;
        }
        let mut body = cause.body.clone();
        body.insert("hook".into(), json!(self.defs[hook].cfg.name));
        body.insert("cause".into(), json!(cause.name));
        if let Value::Object(m) = more {
            body.extend(m);
        }
        self.dispatch(
            Event {
                name: name.into(),
                body,
                depth: cause.depth,
                result: true,
            },
            now,
        );
    }

    fn dispatch(&mut self, mut ev: Event, now: SystemTime) {
        if ev.depth > MAX_DEPTH {
            println!(
                "{} フックのつながりが {MAX_DEPTH} 段を超えたので止めた（{}）",
                localtime::hms(now),
                ev.name
            );
            return;
        }
        match wakeio::uuid_v7(now) {
            Ok(id) => ev.body.insert("eventID".into(), json!(id)),
            Err(e) => {
                eprintln!("警告: ID を作れないので、フックを動かさない: {e:#}");
                return;
            }
        };
        ev.body.insert("version".into(), json!(VERSION));
        ev.body.insert("event".into(), json!(ev.name));
        ev.body.insert("ts".into(), json!(localtime::iso(now)));
        ev.body.insert("unix_ms".into(), json!(unix_ms(now)));
        for i in 0..self.defs.len() {
            let c = &self.defs[i].cfg;
            let from = |h: Option<&Value>| {
                c.from.is_empty() || c.from.iter().any(|f| h == Some(&json!(f)))
            };
            if !c.on.contains(&ev.name) || (ev.result && !from(ev.body.get("hook"))) {
                continue;
            }
            match self.defs[i].admit(&ev, now) {
                Ok(()) if self.defs[i].running => self.defs[i].pending.push_back(ev.clone()),
                Ok(()) => self.start(i, ev.clone(), now),
                Err(None) => {} // 切ってあるときは、何も出さず記録もしない
                Err(Some((why, text))) => {
                    let n = &self.defs[i].cfg.name;
                    println!("{}   [{n}] {text}", localtime::hms(now));
                    self.write(now, n, &ev, "limited", json!({"reason": why}));
                    self.report(i, "limited", &ev, json!({"reason": why}), now);
                }
            }
        }
    }

    fn start(&mut self, i: usize, ev: Event, now: SystemTime) {
        let d = &mut self.defs[i];
        d.running = true;
        let c = d.cfg.clone();
        let switch = d.switch.clone();
        let worker = d.worker.clone();
        if c.mute_s > 0.0 {
            self.muted_until = Some(Instant::now() + Duration::from_secs_f32(c.mute_s));
        }
        // 動かす前に書いておく。途中で落ちても、回数の上限をすり抜けない。
        self.write(now, &c.name, &ev, "started", json!({}));
        let (tx, event) = (self.tx.clone(), ev.clone());
        std::thread::spawn(move || {
            let t = Instant::now();
            // 動かす直前に、もう一度印を見る。
            let on = switch.is_none_or(|p| enabled_until(&p, SystemTime::now()).is_some());
            let result = if !on {
                Err(anyhow::anyhow!("動かす直前に無効になった"))
            } else if let Some(w) = worker {
                w(&Value::Object(event.body.clone()))
            } else if c.run.is_empty() {
                post(&c, &event)
            } else {
                run(&c, &event)
            };
            let _ = tx.send(Done {
                hook: i,
                event,
                seconds: t.elapsed().as_secs_f64(),
                result,
            });
        });
        self.report(i, "started", &ev, json!({}), now);
    }

    fn complete(&mut self, d: Done, now: SystemTime) {
        let c = self.defs[d.hook].cfg.clone();
        let (hms, s) = (localtime::hms(now), d.seconds);
        let seconds = json!((s * 1000.0).round() / 1000.0);
        self.defs[d.hook].running = false;
        match d.result {
            Ok(out) => {
                println!("{hms}   [{}] 済んだ（{s:.1}秒）", c.name);
                let head: String = out.trim().chars().take(1000).collect();
                let more = json!({"seconds": seconds, "output": head});
                self.write(now, &c.name, &d.event, "delivered", more);
                self.report(
                    d.hook,
                    "delivered",
                    &d.event,
                    json!({"seconds": seconds}),
                    now,
                );
                if !c.emit.is_empty() {
                    self.emit(&c, &d.event, &out, now);
                }
            }
            Err(e) => {
                let e = format!("{e:#}");
                println!("{hms}   [{}] 失敗（やり直さない）: {e}", c.name);
                let more = json!({"seconds": seconds, "error": e});
                self.write(now, &c.name, &d.event, "failed", more.clone());
                self.report(d.hook, "failed", &d.event, more, now);
            }
        }
        // 待っていた分。止めてあれば捨てる。
        if !self.defs[d.hook].running
            && let Some(ev) = self.defs[d.hook].pending.pop_front()
        {
            self.start(d.hook, ev, now);
        }
    }

    /// フックの標準出力を、次のできごととして流す。
    fn emit(&mut self, c: &HookConfig, cause: &Event, out: &str, now: SystemTime) {
        if out.trim().is_empty() {
            return; // 何も出さなければ、流さない
        }
        let Ok(Value::Object(data)) = serde_json::from_str::<Value>(out.trim()) else {
            println!(
                "{}   [{}] 出力が JSON のオブジェクトではないので、流さない",
                localtime::hms(now),
                c.name
            );
            return;
        };
        // 書き起こしが空なら、聞き取れなかったということなので流さない。
        if c.emit == "transcript"
            && data
                .get("text")
                .and_then(Value::as_str)
                .is_none_or(|t| t.trim().is_empty())
        {
            return;
        }
        let mut body = cause.body.clone();
        if let Some(t) = data.get("text") {
            body.insert("text".into(), t.clone());
        }
        body.insert("data".into(), Value::Object(data));
        body.insert("hook".into(), json!(c.name));
        self.dispatch(
            Event {
                name: c.emit.clone(),
                body,
                depth: cause.depth + 1,
                result: false,
            },
            now,
        );
    }
}

type Refused = Option<(&'static str, &'static str)>;

impl Def {
    /// 動かしてよいか。よければ回数に数える。Err(None) は、切ってあるとき。
    fn admit(&mut self, ev: &Event, now: SystemTime) -> std::result::Result<(), Refused> {
        let c = &self.cfg;
        if let Some(p) = &self.switch
            && enabled_until(p, now).is_none()
        {
            return Err(None);
        }
        if let Some(s) = ev.body.get("speech_s").and_then(Value::as_f64)
            && s < c.min_speech_s as f64
        {
            return Err(Some(("too_short", "声が短すぎるので、動かさない")));
        }
        // 時計が戻ったときは、先の時刻の分も数えたままにする（動かさない側に倒す）。
        while self.starts.front().is_some_and(|&t| {
            now.duration_since(t)
                .is_ok_and(|d| d >= Duration::from_secs(3600))
        }) {
            self.starts.pop_front();
        }
        if c.max_per_hour > 0 && self.starts.len() >= c.max_per_hour as usize {
            return Err(Some(("limit", "1時間の上限なので、動かさない")));
        }
        let gap = Duration::from_secs_f32(c.min_interval_s);
        if !gap.is_zero()
            && self
                .starts
                .back()
                .is_some_and(|&t| now.duration_since(t).map_or(true, |d| d < gap))
        {
            return Err(Some(("interval", "前から間がないので、動かさない")));
        }
        if self.running && self.pending.len() >= c.queue {
            return Err(Some(("busy", "前の分が終わっていないので、動かさない")));
        }
        self.starts.push_back(now);
        Ok(())
    }
}

/// プログラムを起動し、JSON を標準入力に渡す。標準出力を返す。
fn run(c: &HookConfig, ev: &Event) -> Result<String> {
    let mut child = Command::new(&c.run[0])
        .args(&c.run[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .env("UMAYADO_EVENT", &ev.name)
        .process_group(0) // 打ち切るとき、子どもの子どもまでまとめて止める
        .spawn()
        .with_context(|| format!("起動できない: {}", c.run[0]))?;
    let deadline = Instant::now() + Duration::from_secs_f32(c.timeout_s);
    let mut stdin = child.stdin.take().context("標準入力がない")?;
    let line = format!("{}\n", Value::Object(ev.body.clone()));
    // 読まないプログラムもあるので、別のスレッドで渡し、失敗しても構わない。
    std::thread::spawn(move || {
        let _ = stdin.write_all(line.as_bytes());
    });
    let out = child.stdout.take().context("標準出力がない")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.take(MAX_OUTPUT + 1).read_to_end(&mut b);
        let _ = tx.send(b);
    });
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            // SAFETY: 自分が作った、まだ回収していないプロセスのグループに送る。
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.wait();
            bail!("{:.0}秒で終わらないので打ち切った", c.timeout_s);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        bail!("{status}");
    }
    // 裏に残した子が標準出力を持ち続けていても、長くは待たない。
    let b = rx
        .recv_timeout(Duration::from_secs(1))
        .context("標準出力が閉じない")?;
    if b.len() as u64 > MAX_OUTPUT {
        bail!("標準出力が長すぎる");
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}

/// `http://ホスト[:ポート]/道` を分ける。
fn split_url(url: &str) -> Result<(String, String)> {
    let rest = url.strip_prefix("http://").with_context(|| {
        format!("post は http:// で始める（https は run で curl を使う）: {url}")
    })?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains('@') || url.chars().any(|c| c.is_control() || c == ' ') {
        bail!("post が正しくない: {url}");
    }
    let host = if host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:80")
    };
    Ok((host, path.to_string()))
}

/// JSON を 1 回 POST する。200 番台以外は失敗。
fn post(c: &HookConfig, ev: &Event) -> Result<String> {
    let (host, path) = split_url(&c.post)?;
    let deadline = Instant::now() + Duration::from_secs_f32(c.timeout_s);
    let mut body = ev.body.clone();
    body.remove("path"); // この機械の中の場所は、よその機械には要らない
    let body = Value::Object(body).to_string();
    let addr = host
        .to_socket_addrs()?
        .next()
        .with_context(|| format!("宛先が見つからない: {host}"))?;
    let left = || {
        let d = deadline.saturating_duration_since(Instant::now());
        if d.is_zero() {
            bail!("{:.0}秒で終わらないので打ち切った", c.timeout_s);
        }
        Ok(d)
    };
    let mut s = TcpStream::connect_timeout(&addr, left()?)?;
    s.set_write_timeout(Some(left()?))?;
    s.write_all(
        format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )?;
    s.set_read_timeout(Some(left()?))?;
    let mut line = String::new();
    BufReader::new(s.take(4096)).read_line(&mut line)?;
    let code: u16 = line
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .with_context(|| format!("応答が HTTP ではない: {}", line.trim()))?;
    if !(200..300).contains(&code) {
        bail!("HTTP {code}");
    }
    Ok(format!("HTTP {code}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("umayado-hooks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sh(name: &str, on: &[&str], script: &str) -> HookConfig {
        HookConfig {
            name: name.into(),
            on: on.iter().map(|s| s.to_string()).collect(),
            run: vec!["/bin/sh".into(), "-c".into(), script.into()],
            ..HookConfig::default()
        }
    }

    fn hooks(c: &[HookConfig], d: &Path) -> Hooks {
        Hooks::with_runtime_dir(c, d, Some(d)).unwrap()
    }

    fn rows(d: &Path) -> Vec<(String, String, String)> {
        std::fs::read_to_string(d.join("hooks.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                let g = |k: &str| v[k].as_str().unwrap_or("").to_string();
                (g("hook"), g("event"), g("result"))
            })
            .collect()
    }

    fn count(r: &[(String, String, String)], hook: &str, result: &str) -> usize {
        r.iter().filter(|x| x.0 == hook && x.2 == result).count()
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn config_mistakes_are_found() {
        let ok = sh("a", &["wake"], "true");
        assert!(check(std::slice::from_ref(&ok)).is_ok());
        let bad = |f: &dyn Fn(&mut HookConfig)| {
            let mut c = ok.clone();
            f(&mut c);
            assert!(check(&[c.clone()]).is_err(), "{c:?}");
        };
        bad(&|c| c.name.clear());
        bad(&|c| c.on.clear());
        bad(&|c| c.on = vec!["wakeup".into()]);
        bad(&|c| c.run.clear());
        bad(&|c| c.post = "http://a/".into());
        bad(&|c| c.emit = "wake".into());
        bad(&|c| c.emit = "failed".into());
        bad(&|c| c.emit = "Text".into());
        bad(&|c| c.timeout_s = 0.0);
        bad(&|c| c.timeout_s = f32::NAN);
        bad(&|c| c.min_interval_s = -1.0);
        bad(&|c| c.switch = "../x".into());
        bad(&|c| c.from = vec!["b".into()]);
        assert!(check(&[ok.clone(), ok.clone()]).is_err());
        for u in [
            "",
            "https://a/x",
            "http:///x",
            "http://a/x\r\ny",
            "http://u:p@a/",
        ] {
            assert!(split_url(u).is_err(), "{u:?}");
        }
        assert_eq!(split_url("http://a").unwrap(), ("a:80".into(), "/".into()));
    }

    /// 書き起こしのつながり: utterance → (偽の書き起こし) → transcript → 次のフック。
    #[test]
    fn output_becomes_the_next_event() {
        let d = dir("chain");
        let mut stt = sh(
            "stt",
            &["utterance"],
            "cat >/dev/null; echo '{\"text\":\"照明点けて\",\"score\":0.9}'",
        );
        stt.emit = "transcript".into();
        let mut empty = sh("empty", &["utterance"], "echo '{\"text\":\" \"}'");
        empty.emit = "transcript".into();
        let mut broken = sh("broken", &["utterance"], "echo こわれた");
        broken.emit = "transcript".into();
        let out = d.join("got").display().to_string();
        let sink = sh("sink", &["transcript"], &format!("cat >> {out}"));
        let mut h = hooks(&[stt, empty, broken, sink], &d);
        h.fire(
            "utterance",
            SystemTime::now(),
            json!({"callID": "c1", "text": "名前", "name": "名前", "clip": "a.wav"}),
        );
        h.finish(LONG);
        let got = std::fs::read_to_string(&out).unwrap();
        assert_eq!(got.lines().count(), 1, "{got}");
        let v: Value = serde_json::from_str(&got).unwrap();
        assert_eq!(v["event"], "transcript");
        assert_eq!(v["text"], "照明点けて");
        assert_eq!(v["name"], "名前");
        assert_eq!(v["data"]["score"], 0.9);
        assert_eq!((&v["callID"], &v["clip"]), (&json!("c1"), &json!("a.wav")));
        assert_eq!(v["version"], VERSION);
        // ミリ秒の時刻は、秒までの ts と、ID に入っている時刻に合う。
        let ms = v["unix_ms"].as_u64().unwrap();
        assert_eq!(
            localtime::iso(UNIX_EPOCH + Duration::from_millis(ms)),
            v["ts"].as_str().unwrap()
        );
        let id = v["eventID"].as_str().unwrap().replace('-', "");
        assert_eq!(u64::from_str_radix(&id[..12], 16).unwrap(), ms);
        assert_eq!(v["eventID"].as_str().unwrap().as_bytes()[14], b'7');
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 本体の中の書き起こし: 空の文字と失敗は流れず、文字があるときだけ transcript になる。
    #[test]
    fn dictation_feeds_transcript() {
        let d = dir("dictation");
        let out = d.join("got").display().to_string();
        let mut sink = sh("sink", &["transcript"], &format!("cat >> {out}"));
        sink.from = vec![DICTATION.into()];
        let mut h = hooks(&[sink], &d);
        h.add_dictation(Arc::new(|e: &Value| match e["path"].as_str() {
            Some("ok") => Ok(json!({"text": "照明つけて", "confidence": 0.9}).to_string()),
            Some("quiet") => Ok(json!({"text": "", "confidence": 0.1}).to_string()),
            _ => bail!("読めない"),
        }))
        .unwrap();
        for p in ["quiet", "bad", "ok"] {
            h.fire("utterance", SystemTime::now(), json!({"path": p}));
            h.finish(LONG);
        }
        let got = std::fs::read_to_string(&out).unwrap();
        assert_eq!(got.lines().count(), 1, "{got}");
        let v: Value = serde_json::from_str(&got).unwrap();
        assert_eq!(v["text"], "照明つけて");
        assert_eq!(v["data"]["confidence"], 0.9);
        assert_eq!(count(&rows(&d), DICTATION, "failed"), 1);
        // 同じ名前のフックがあれば、断る。
        let same = sh(DICTATION, &["wake"], "true");
        let w: Worker = Arc::new(|_: &Value| Ok(String::new()));
        assert!(hooks(&[same], &d).add_dictation(w).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 自分で自分を呼ぶつながりは、決まった段数で止まる。
    #[test]
    fn loops_stop() {
        let d = dir("loop");
        let mut a = sh("a", &["wake", "again"], "echo '{}'");
        a.emit = "again".into();
        let mut h = hooks(&[a], &d);
        h.fire("wake", SystemTime::now(), json!({}));
        h.finish(LONG);
        assert_eq!(count(&rows(&d), "a", "started"), 1 + MAX_DEPTH as usize);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 遅い、落ちる、起動できないフック。聞き取り側はすぐ戻り、失敗は連鎖しない。
    #[test]
    fn slow_and_broken_hooks_do_not_block() {
        let d = dir("bad");
        let mut slow = sh("slow", &["wake"], "sleep 30 & sleep 30");
        slow.timeout_s = 0.3;
        slow.queue = 1;
        let crash = sh("crash", &["wake"], "kill -SEGV $$");
        let mut none = sh("none", &["wake"], "");
        none.run = vec!["/nonexistent/x".into()];
        let mut big = sh("big", &["wake"], "head -c 200000 /dev/zero; exit 0");
        big.timeout_s = 5.0;
        // 失敗で動き、自分も失敗する
        let on_failed = sh("on_failed", &["failed"], "exit 1");
        let mut only = sh("only", &["failed"], "true");
        only.from = vec!["crash".into()];
        let mut h = hooks(&[slow, crash, none, big, on_failed, only], &d);
        let t = Instant::now();
        for _ in 0..4 {
            h.fire("wake", SystemTime::now(), json!({}));
        }
        assert!(
            t.elapsed() < Duration::from_millis(250),
            "{:?}",
            t.elapsed()
        );
        h.finish(LONG);
        assert!(!h.busy());
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        let r = rows(&d);
        // slow: 1つ動き、1つ待ち、2つ溢れた
        assert_eq!(
            (count(&r, "slow", "failed"), count(&r, "slow", "limited")),
            (2, 2)
        );
        for n in ["crash", "none", "big"] {
            assert_eq!(count(&r, n, "failed"), 4, "{n}");
        }
        assert_eq!(count(&r, "only", "delivered"), 4);
        // 失敗で動いたフックの失敗では、もう動かない
        let n = count(&r, "on_failed", "started") + count(&r, "on_failed", "limited");
        assert_eq!(n, 2 + 4 * 3);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn at(s: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(s)
    }

    #[test]
    fn switch_and_limits() {
        let d = dir("limits");
        let c = HookConfig {
            switch: "on".into(),
            max_per_hour: 3,
            min_interval_s: 3.0,
            min_speech_s: 0.4,
            queue: 0,
            ..sh("muse", &["utterance"], "true")
        };
        let ev = |s: f64| Event {
            name: "utterance".into(),
            body: json!({"speech_s": s}).as_object().unwrap().clone(),
            depth: 0,
            result: false,
        };
        let mut h = hooks(std::slice::from_ref(&c), &d);
        let x = &mut h.defs[0];
        let on = d.join("on");
        // 印なし、期限切れ、ちょうど期限、1時間より先、壊れた印
        assert_eq!(x.admit(&ev(1.0), at(1000)), Err(None));
        for bad in [
            "999",
            "1000",
            "4601",
            "abc",
            "",
            "-1",
            "99999999999999999999",
        ] {
            std::fs::write(&on, bad).unwrap();
            assert_eq!(x.admit(&ev(1.0), at(1000)), Err(None), "{bad}");
        }
        std::fs::write(&on, "2800\n").unwrap();
        let why = |r: std::result::Result<(), Refused>| r.unwrap_err().unwrap().0;
        assert_eq!(why(x.admit(&ev(0.39), at(1000))), "too_short");
        assert_eq!(x.admit(&ev(1.0), at(1000)), Ok(()));
        assert_eq!(why(x.admit(&ev(1.0), at(1002))), "interval");
        assert_eq!(x.admit(&ev(1.0), at(1003)), Ok(()));
        x.running = true;
        assert_eq!(why(x.admit(&ev(1.0), at(1006))), "busy");
        x.running = false;
        assert_eq!(x.admit(&ev(1.0), at(1006)), Ok(()));
        assert_eq!(why(x.admit(&ev(1.0), at(1100))), "limit");
        assert_eq!(x.admit(&ev(1.0), at(2800)), Err(None));
        std::fs::write(&on, "forever").unwrap();
        assert_eq!(why(x.admit(&ev(1.0), at(4599))), "limit");
        assert_eq!(x.admit(&ev(1.0), at(4600)), Ok(()));
        assert!(x.admit(&ev(1.0), at(900)).is_err()); // 時計が戻った
        // 記録から数え直す。結果は started だけに付く相手にも届く
        let mut post = sh("chime", &["started"], "true");
        post.from = vec!["muse".into()];
        let both = [c, post];
        let mut h = hooks(&both, &d);
        let now = SystemTime::now();
        h.fire("utterance", now, json!({"speech_s": 1.0}));
        h.fire("utterance", now, json!({"speech_s": 1.0}));
        h.finish(LONG);
        let r = rows(&d);
        assert_eq!(
            (count(&r, "muse", "delivered"), count(&r, "muse", "limited")),
            (1, 1)
        );
        assert_eq!(count(&r, "chime", "delivered"), 1);
        assert_eq!(hooks(&both, &d).defs[0].starts.len(), 1);
        std::fs::remove_file(&on).unwrap();
        h.fire(
            "utterance",
            now + Duration::from_secs(9),
            json!({"speech_s": 1.0}),
        );
        assert_eq!(rows(&d).len(), r.len());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn posts_json() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let mut v = Vec::new();
            for reply in ["HTTP/1.0 200 OK\r\n\r\n", "HTTP/1.1 500 x\r\n\r\n"] {
                let (mut s, _) = l.accept().unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                while !got.ends_with(b"}") {
                    let n = s.read(&mut buf).unwrap();
                    got.extend_from_slice(&buf[..n]);
                }
                s.write_all(reply.as_bytes()).unwrap();
                v.push(String::from_utf8(got).unwrap());
            }
            v
        });
        let d = dir("post");
        let c = HookConfig {
            name: "g".into(),
            on: vec!["utterance".into()],
            post: format!("http://{addr}/wake-event"),
            timeout_s: 3.0,
            ..HookConfig::default()
        };
        let mut h = hooks(&[c], &d);
        let now = SystemTime::now();
        for _ in 0..2 {
            h.fire(
                "utterance",
                now,
                json!({"text": "名前", "clip": "a.wav", "path": "/home/x/a.wav"}),
            );
        }
        h.finish(LONG);
        let got = t.join().unwrap();
        assert!(got[0].starts_with("POST /wake-event HTTP/1.1\r\n"));
        let v: Value = serde_json::from_str(got[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!((&v["text"], &v["clip"]), (&json!("名前"), &json!("a.wav")));
        assert!(v.get("path").is_none());
        let id = v["eventID"].as_str().unwrap().replace('-', "");
        let ms = u64::from_str_radix(&id[..12], 16).unwrap() as u128;
        assert_eq!(ms, now.duration_since(UNIX_EPOCH).unwrap().as_millis());
        let r = rows(&d);
        assert_eq!(
            (count(&r, "g", "delivered"), count(&r, "g", "failed")),
            (1, 1)
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
