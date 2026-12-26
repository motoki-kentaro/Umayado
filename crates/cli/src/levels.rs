//! levels: 大きさの線（[hear] の *_below_*_db）を決めるための表。録音を読むだけで、設定も録音も変えず、外へも出さない。
//!
//! 名前に反応した音、惜しい音、登録した声、部屋の音について、登録した声との差 [dB] の散らばりと、
//! 線をいくつにすると何件落ちるかを出す。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use umayado_core::wake::{Event, EventKind, Step, voice_level};
use umayado_core::{Config, NameDetector};

use crate::wakeio;

pub struct Args<'a> {
    pub enroll: &'a Path,
    pub out_dir: Option<&'a Path>,
    pub real: &'a [PathBuf],
    pub room: &'a [PathBuf],
    pub marks: Option<&'a Path>,
    pub json: bool,
}

const ENROLLED: &str = "登録した声";
const REAL: &str = "本物の呼びかけ";
const FALSE: &str = "本物でない反応";
const UNKNOWN: &str = "反応（未確認）";
const DROPPED: &str = "線で落とした音";
const NEAR: &str = "惜しい音";
const ROOM: &str = "部屋の音";
const GROUPS: [&str; 7] = [ENROLLED, REAL, FALSE, UNKNOWN, DROPPED, NEAR, ROOM];
/// 表に出す線の値 [dB]。
const LINES: [f64; 9] = [4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 20.0];
/// 案を出すのに要る本物の数と、本物から離す余裕 [dB]。
const MIN_REAL: usize = 20;
const MARGIN_DB: f64 = 3.0;

struct Item {
    group: &'static str,
    /// 登録した声との差。小さい声ほど負 [dB]。
    level_db: f64,
    /// 続きの声の大きめの所（合わせて 0.1 秒分）と、名前を呼んだ声との差 [dB]。
    follow_db: Option<f64>,
    from: String,
    at: String,
}

pub fn run(cfg: &Config, a: Args) -> Result<()> {
    let (mut det, en, _) = wakeio::build_detector(cfg, a.enroll)?;
    let rate = cfg.features.sample_rate;
    let reference = det.references().level();
    let segs = wakeio::reference_segments(cfg, a.enroll, &en)?;
    let mut items: Vec<Item> = segs
        .iter()
        .zip(&en.takes)
        .map(|(s, t)| Item {
            group: ENROLLED,
            level_db: voice_level(s, rate) - reference,
            follow_db: None,
            from: t.file.clone(),
            at: t.style.clone(),
        })
        .collect();

    let default_dir = PathBuf::from(&cfg.hear.out_dir);
    let out_dir = a.out_dir.unwrap_or(&default_dir);
    let marks = match a.marks {
        Some(p) => read_marks(p)?,
        None => {
            let p = out_dir.join("marks.tsv");
            if p.exists() {
                read_marks(&p)?
            } else {
                HashMap::new()
            }
        }
    };
    // 保存から消えた録音と、登録し直す前の記録は使わない。
    let (mut gone, mut old) = (0usize, 0usize);
    for (file, near) in [("heard.jsonl", false), ("near.jsonl", true)] {
        let p = out_dir.join(file);
        if !p.exists() {
            continue;
        }
        for line in std::fs::read_to_string(&p)?.lines() {
            let v: Value = serde_json::from_str(line)
                .with_context(|| format!("{} の形式が不正", p.display()))?;
            let (Some(clip), Some(ts)) = (v["clip"].as_str(), v["ts"].as_str()) else {
                continue;
            };
            if ts < en.created.as_str() {
                old += 1;
                continue;
            }
            let wav = out_dir.join("clips").join(clip);
            if !wav.exists() {
                gone += 1;
                continue;
            }
            let x = wakeio::highpassed(cfg, &wakeio::read_mono(&wav, rate)?)?;
            let at = |k: &str| {
                let t = v[k].as_f64()? - v["start_s"].as_f64()?;
                Some(((t * rate as f64) as usize).min(x.len()))
            };
            let Some(s) = nearest(&mut det, &x, at("name_at_s"))? else {
                gone += 1;
                continue;
            };
            let follow_db = at("name_at_s").zip(at("speech_end_s")).and_then(|(b, e)| {
                follow(x.get(b..e)?, rate).map(|f| f - (s.level_db + reference))
            });
            items.push(Item {
                group: marks
                    .get(clip)
                    .copied()
                    .unwrap_or(match (near, &v["quiet"]) {
                        (false, _) => UNKNOWN,
                        (true, Value::Bool(true)) => DROPPED,
                        (true, _) => NEAR,
                    }),
                level_db: s.level_db,
                follow_db,
                from: clip.into(),
                at: ts.into(),
            });
        }
    }

    let mut silent = Vec::new();
    for (wavs, real) in [(a.real, true), (a.room, false)] {
        for p in wavs {
            let x = wakeio::highpassed(cfg, &wakeio::read_mono(p, rate)?)?;
            let (mut steps, mut events) = (Vec::<Step>::new(), Vec::<Event>::new());
            det.set_reset_on_detect(true);
            det.reset();
            det.push(&x, &mut steps, &mut events)?;
            det.finish(&mut events);
            let from = p.display().to_string();
            let hits = events.iter().filter(|e| e.kind == EventKind::Detection);
            if real && hits.count() == 0 {
                silent.push(from.clone());
            }
            let sec = |n: u64| format!("{:.2}秒", n as f64 / rate as f64);
            for e in &events {
                let hit = e.kind == EventKind::Detection;
                if real && !hit {
                    continue;
                }
                items.push(Item {
                    group: match (real, hit) {
                        (true, _) => REAL,
                        (_, true) => FALSE,
                        _ => NEAR,
                    },
                    level_db: e.level_db,
                    follow_db: None,
                    from: from.clone(),
                    at: sec(e.decided_at),
                });
            }
            if !real {
                items.extend(steps.iter().map(|s| Item {
                    group: ROOM,
                    level_db: s.level_db,
                    follow_db: None,
                    from: from.clone(),
                    at: sec(s.end),
                }));
            }
        }
    }

    let mut by: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for i in &items {
        by.entry(i.group).or_default().push(i.level_db);
    }
    by.values_mut().for_each(|v| v.sort_by(f64::total_cmp));
    let of = |g: &str| by.get(g).map_or(&[][..], |v| v);
    let (suggest, why) = suggest(of(REAL), of(FALSE));
    let shifted = shifted(of(REAL));
    let set = [
        ("wake_below_enroll_db", cfg.hear.wake_below_enroll_db),
        ("end_below_name_db", cfg.hear.end_below_name_db),
        ("start_below_name_db", cfg.hear.start_below_name_db),
    ];

    if a.json {
        let groups: Vec<Value> = GROUPS
            .iter()
            .filter(|g| !of(g).is_empty())
            .map(|g| {
                let v = of(g);
                let mut o = json!({"group": g, "count": v.len(), "min": r1(v[0]), "p10": r1(pct(v, 0.1)),
                    "median": r1(pct(v, 0.5)), "p90": r1(pct(v, 0.9)), "max": r1(v[v.len() - 1])});
                if *g != ROOM {
                    o["dropped"] = LINES
                        .iter()
                        .map(|l| json!({"line_db": l, "count": below(v, *l)}))
                        .collect();
                }
                let mut f = follows(&items, g);
                if !f.is_empty() {
                    f.sort_by(f64::total_cmp);
                    o["follow_db"] = json!({"count": f.len(), "min": r1(f[0]), "median": r1(pct(&f, 0.5)),
                        "dropped": LINES.iter().map(|l| json!({"line_db": l, "count": below(&f, *l)})).collect::<Vec<_>>()});
                }
                o
            })
            .collect();
        let list: Vec<Value> = items
            .iter()
            .filter(|i| i.group != ROOM)
            .map(|i| json!({"group": i.group, "level_db": r1(i.level_db), "follow_db": i.follow_db.map(r1), "from": i.from, "at": i.at}))
            .collect();
        let doc = json!({
            "enroll": en.name, "enrolled_level_dbfs": r1(reference),
            "settings": set.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
            "groups": groups, "items": list,
            "suggest_wake_below_enroll_db": suggest, "suggest_reason": why,
            "level_shift_warning": shifted,
            "real_without_detection": silent, "skipped_missing_clips": gone, "skipped_before_enroll": old,
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }

    println!(
        "登録 {}: 登録した声の大きさ（中央） {reference:.1} dBFS。下の数字は、これとの差 [dB]（小さい声ほど負）",
        en.name
    );
    println!(
        "今の設定: {}",
        set.map(|(k, v)| format!("{k} = {v}{}", if v == 0.0 { "（切）" } else { "" }))
            .join("、")
    );
    println!("\n種類 | 件数 | 最小 | 下から1割 | 中央 | 上から1割 | 最大");
    for g in GROUPS {
        let v = of(g);
        if v.is_empty() {
            println!("{g} | 0");
            continue;
        }
        println!(
            "{g} | {} | {:+.1} | {:+.1} | {:+.1} | {:+.1} | {:+.1}",
            v.len(),
            v[0],
            pct(v, 0.1),
            pct(v, 0.5),
            pct(v, 0.9),
            v[v.len() - 1]
        );
    }
    let table = |title: &str, rows: Vec<(&str, Vec<f64>)>| {
        println!("\n{title}");
        println!("線 [dB] | {}", LINES.map(|l| format!("{l:.0}")).join(" | "));
        for (g, v) in rows {
            println!(
                "{g}（{} 件） | {}",
                v.len(),
                LINES.map(|l| below(&v, l).to_string()).join(" | ")
            );
        }
    };
    let rows = |f: &dyn Fn(&str) -> Vec<f64>| -> Vec<(&str, Vec<f64>)> {
        GROUPS[..6]
            .iter()
            .map(|g| (*g, f(g)))
            .filter(|(_, v)| !v.is_empty())
            .collect()
    };
    table(
        "wake_below_enroll_db をこの値にすると、落ちる件数",
        rows(&|g| of(g).to_vec()),
    );
    let f = rows(&|g| follows(&items, g));
    if !f.is_empty() {
        table(
            "start_below_name_db をこの値にすると、続きの声とみなさなくなる件数（目安）",
            f,
        );
    }
    println!();
    match suggest {
        Some(v) => println!("案: wake_below_enroll_db = {v:.1}（{why}）"),
        None => println!("案: 切（0）のまま（{why}）"),
    }
    if let Some(w) = shifted {
        println!("注意: {w}");
    }
    if !silent.is_empty() {
        println!(
            "本物として渡されたが、反応しなかった録音: {}",
            silent.join("、")
        );
    }
    if gone + old > 0 {
        println!("使わなかった記録: 録音が残っていない {gone} 件、今の登録より前 {old} 件");
    }
    if !of(UNKNOWN).is_empty() || !of(DROPPED).is_empty() {
        println!(
            "本物かどうかは、{} の録音を聞いて marks.tsv に書く（1行に「録音の名前<タブ>本物」か「録音の名前<タブ>違う」）。一覧は --json で出る。",
            out_dir.join("clips").display()
        );
    }
    println!("詳しい手順: docs/tuning.md");
    Ok(())
}

/// 切り出した録音の中で、登録音にいちばん近い所。`name_at` が分かっていれば、その前後 0.3 秒から探す。
fn nearest(det: &mut NameDetector, x: &[f32], name_at: Option<usize>) -> Result<Option<Step>> {
    let (mut steps, mut events) = (Vec::new(), Vec::new());
    det.set_reset_on_detect(false);
    det.reset();
    // 名前の終わりが窓の刻みに合うよう、前に無音を足す。録音の頭には、名前の前の音が 0.5 秒しかない。
    let slide = (det.config().slide_s * 16_000.0) as usize;
    let end = name_at.unwrap_or(x.len());
    let pad = (slide - end % slide) % slide;
    det.push(&vec![0.0; pad], &mut steps, &mut events)?;
    det.push(x, &mut steps, &mut events)?;
    let want = (end + pad) as i64;
    Ok(steps
        .into_iter()
        .filter(|s| name_at.is_none() || (s.end as i64 - want).abs() <= 4_800)
        .min_by(|a, b| a.distance.total_cmp(&b.distance)))
}

/// 続きの声の、大きいほうから合わせて 0.1 秒の所の大きさ [dBFS]。
fn follow(x: &[f32], rate: u32) -> Option<f64> {
    let h = (rate / 100) as usize;
    let mut db: Vec<f64> = x.chunks_exact(h).map(|f| voice_level(f, rate)).collect();
    db.sort_by(|a, b| b.total_cmp(a));
    db.get(9).copied()
}

fn follows(items: &[Item], g: &str) -> Vec<f64> {
    items
        .iter()
        .filter(|i| i.group == g)
        .filter_map(|i| i.follow_db)
        .collect()
}

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// 並べた値の分位。
fn pct(v: &[f64], q: f64) -> f64 {
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn below(v: &[f64], line: f64) -> usize {
    v.iter().filter(|&&x| x <= -line).count()
}

/// 線の案。本物のいちばん小さい声から余裕を引いた値。本物でない反応を 1 つも落とせないなら出さない。
fn suggest(real: &[f64], wrong: &[f64]) -> (Option<f64>, String) {
    if real.len() < MIN_REAL {
        return (
            None,
            format!(
                "本物の呼びかけが {} 件しかない。{MIN_REAL} 件は要る",
                real.len()
            ),
        );
    }
    let line = (MARGIN_DB - real[0]).max(MARGIN_DB).ceil();
    let n = below(wrong, line);
    let text = format!(
        "本物のいちばん小さい声 {:+.1} dB から {MARGIN_DB:.0} dB 余裕を取った値。本物でない反応 {} 件のうち {n} 件が落ちる",
        real[0],
        wrong.len()
    );
    ((n > 0).then_some(line), text)
}

/// 本物の呼びかけが、登録した声と全体にずれているか。マイクの音量や置き場所を変えた疑い。
fn shifted(real: &[f64]) -> Option<String> {
    if real.len() < 5 {
        return None;
    }
    let m = pct(real, 0.5);
    (m.abs() >= 5.0).then(|| {
        format!(
            "本物の呼びかけが、登録した声より全体に {m:+.1} dB ずれている。登録のあとでマイクの音量か置き場所を変えたなら、登録し直す"
        )
    })
}

fn read_marks(p: &Path) -> Result<HashMap<String, &'static str>> {
    let text = std::fs::read_to_string(p).with_context(|| format!("{} を読めない", p.display()))?;
    let mut m = HashMap::new();
    for l in text.lines().map(str::trim) {
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let mut w = l.split('\t');
        let (clip, mark) = (w.next().unwrap_or(""), w.next().unwrap_or("").trim());
        let g = match mark {
            "本物" | "real" => REAL,
            "違う" | "false" => FALSE,
            _ => bail!("{} の印が分からない（本物 か 違う）: {l}", p.display()),
        };
        m.insert(clip.to_string(), g);
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestion_needs_enough_real_calls_and_something_to_drop() {
        let mut real = vec![0.0; 20];
        real[0] = -5.8;
        assert_eq!(suggest(&real, &[-16.0, -14.1]).0, Some(9.0));
        assert_eq!(suggest(&real, &[-8.0]).0, None);
        assert_eq!(suggest(&real[..19], &[-16.0]).0, None);
        // 本物がどれも登録より大きくても、余裕の分は残す。
        assert_eq!(suggest(&[4.0; 20], &[-16.0]).0, Some(3.0));
    }

    #[test]
    fn a_shift_of_the_whole_is_reported() {
        assert!(shifted(&[-7.0; 5]).is_some());
        assert!(shifted(&[-1.0; 5]).is_none());
        assert!(shifted(&[-7.0; 4]).is_none());
    }
}
