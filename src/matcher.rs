// src/matcher.rs
//
// 统一 DP 重构：原文 / 拼音首字母 / 全拼 三个来源共用一个 run_dp 打分。
// 附加约定（与 pinyin.rs 对齐）：
//   - 拼音串中 '\x01' 是隐形墙，不可命中、不可跨越。
//   - 反向匹配只做「词序反转、词内保序」：hi good -> good hi，而非 doog ih。
//   - 拼音字母沿用 MATCH_BASE(10)；拼满整字额外奖分档：full 用 FULL(25)，
//     init 用 INIT(8)——避免两个首字母靠数量堆分压过连续块。
//   - 原文：来源权重 origin_bonus 随命中密度在 [MIN, CAP] 递减。不写死「拼音永远赢」。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::pinyin::PinyinData;

const MAX_MATCHES: usize = 500;

// ---- DP 内部打分常量（原文与拼音字母共用基础分）----
const MATCH_BASE: i32 = 10;
const EXACT_BONUS: i32 = 5;
const CONTIGUOUS_BONUS: i32 = 20;
const GAP_PENALTY: i32 = 10;
const BOUNDARY_BONUS: i32 = 10;

// ---- 拼音 / 来源权重 ----
const PINYIN_FULL_WORD_BONUS: i32 = 25;
const PINYIN_INIT_WORD_BONUS: i32 = 8;
const SRC_ORIGIN_BONUS_CAP: i32 = 8;
const SRC_ORIGIN_BONUS_MIN: i32 = 2;
const SRC_INIT_BONUS: i32 = 3;
const SRC_FULL_BONUS: i32 = 0;
const REVERSE_PENALTY: i32 = 3;

fn is_wall(c: char) -> bool { c == '\x01' }

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF)
}
fn has_cjk(s: &str) -> bool { s.chars().any(is_cjk) }

#[derive(Clone)]
pub struct MatchResult {
    pub original_idx: usize,
    pub score: i32,
    pub highlight_indices: HashSet<usize>,
}

thread_local! {
    static FUZZY_BUF: RefCell<FuzzyBuffers> = RefCell::new(FuzzyBuffers::new());
}

struct FuzzyBuffers {
    tchars: Vec<char>,
    qchars: Vec<char>,
    dp_prev: Vec<i32>,
    dp_cur: Vec<i32>,
    par: Vec<Vec<usize>>,
    boundary_prev: Vec<bool>,
    boundary_cur: Vec<bool>,
}
impl FuzzyBuffers {
    fn new() -> Self {
        Self {
            tchars: Vec::with_capacity(256),
            qchars: Vec::with_capacity(64),
            dp_prev: Vec::with_capacity(256),
            dp_cur: Vec::with_capacity(256),
            par: Vec::with_capacity(64),
            boundary_prev: Vec::with_capacity(256),
            boundary_cur: Vec::with_capacity(256),
        }
    }
}

struct Source<'a> {
    chars: &'a [char],
    map: &'a [usize],
    char_ends: Option<&'a [bool]>,
    bonus: i32,
    allow_reverse: bool,
    is_init: bool,
}

// 原文来源：bonus 随命中密度在 [MIN, CAP] 缩放；拼音来源：固定 bonus。
fn origin_bonus(src: &Source, hl: &HashSet<usize>) -> i32 {
    if src.char_ends.is_some() {
        return src.bonus;
    }
    if hl.is_empty() {
        return SRC_ORIGIN_BONUS_MIN;
    }
    let lo = *hl.iter().min().unwrap();
    let hi = *hl.iter().max().unwrap();
    let span = hi.saturating_sub(lo) + 1;
    let density = (hl.len().max(1) as i32).saturating_mul(100) / span.max(1) as i32;
    SRC_ORIGIN_BONUS_MIN + (SRC_ORIGIN_BONUS_CAP - SRC_ORIGIN_BONUS_MIN) * density.clamp(0, 100) / 100
}

fn reorder_words(chars: &[char], map: &[usize]) -> (Vec<char>, Vec<usize>) {
    let mut ends: Vec<usize> = Vec::new();
    for i in 0..chars.len() {
        if chars[i] == ' ' { ends.push(i + 1); }
    }
    if ends.is_empty() || *ends.last().unwrap() != chars.len() {
        ends.push(chars.len());
    }
    let (mut oc, mut om): (Vec<char>, Vec<usize>) = (Vec::new(), Vec::new());
    let mut start = 0;
    for &end in ends.iter().rev() {
        let end = end.min(chars.len());
        if end <= start { continue; }
        oc.extend_from_slice(&chars[start..end]);
        if map.len() >= end { om.extend_from_slice(&map[start..end]); }
        start = end;
    }
    if start < chars.len() {
        oc.extend_from_slice(&chars[start..]);
        if map.len() > start { om.extend_from_slice(&map[start..]); }
    }
    (oc, om)
}

fn quick_contains_chars(t_chars: &[char], q_chars: &[char]) -> bool {
    if q_chars.is_empty() { return true; }
    let mut qi = 0;
    for c in t_chars.iter() {
        if is_wall(*c) { continue; }
        if c == &q_chars[qi] || c.eq_ignore_ascii_case(&q_chars[qi]) {
            qi += 1;
            if qi == q_chars.len() { return true; }
        }
    }
    false
}

pub fn filter(
    items: &[&str],
    pinyin_cache: &HashMap<usize, PinyinData>,
    history: &HashMap<String, u32>,
    query: &str,
) -> Vec<MatchResult> {
    if query.is_empty() {
        return items.iter().enumerate().map(|(idx, _)| MatchResult {
            original_idx: idx,
            score: 0,
            highlight_indices: HashSet::new(),
        }).collect();
    }
    let q_chars: Vec<char> = query.chars().collect();
    let mut results = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if let Some((score, hl)) = score_item(item, pinyin_cache.get(&idx), &q_chars) {
            let hist_bonus = history.get(*item).map_or(0, |&c| (c * 100).min(500)) as i32;
            results.push(MatchResult { original_idx: idx, score: score + hist_bonus, highlight_indices: hl });
        }
    }
    let cmp = |a: &MatchResult, b: &MatchResult| {
        let c = b.score.cmp(&a.score);
        if c != std::cmp::Ordering::Equal { return c; }
        has_cjk(items[b.original_idx]).cmp(&has_cjk(items[a.original_idx]))
    };
    if results.len() > MAX_MATCHES {
        results.select_nth_unstable_by(MAX_MATCHES - 1, &cmp);
        results.truncate(MAX_MATCHES);
        results.sort_unstable_by(&cmp);
    } else {
        results.sort_unstable_by(&cmp);
    }
    results
}

fn score_item(
    item: &str,
    pinyin: Option<&PinyinData>,
    q_chars: &[char],
) -> Option<(i32, HashSet<usize>)> {
    FUZZY_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        let FuzzyBuffers { tchars, qchars, dp_prev, dp_cur, par, boundary_prev, boundary_cur } = &mut *buf;

        tchars.clear();
        tchars.extend(item.chars());
        let ident: Vec<usize> = (0..tchars.len()).collect();

        let mut best = i32::MIN;
        let mut best_hl: HashSet<usize> = HashSet::new();

        let origins: &[Source] = &[Source {
            chars: tchars, map: &ident, char_ends: None,
            bonus: SRC_ORIGIN_BONUS_CAP, allow_reverse: true, is_init: false,
        }];
        if let Some((s, hl)) = run_best(origins, q_chars, qchars, dp_prev, dp_cur, par, boundary_prev, boundary_cur) {
            best = s;
            best_hl = hl;
        }

        if let Some(data) = pinyin {
            let init_c: Vec<char> = init_chars(data);
            let init_m: Vec<usize> = init_map_vec(data);
            let init_e: Vec<bool> = init_ends(data);
            let full_c: Vec<char> = full_chars(data);
            let full_m: Vec<usize> = full_map_vec(data);
            let full_e: Vec<bool> = full_ends(data);

            let mut py_sources: Vec<Source> = Vec::new();
            if !init_c.is_empty() {
                py_sources.push(Source {
                    chars: &init_c, map: &init_m, char_ends: Some(&init_e),
                    bonus: SRC_INIT_BONUS, allow_reverse: false, is_init: true,
                });
            }
            if !full_c.is_empty() {
                py_sources.push(Source {
                    chars: &full_c, map: &full_m, char_ends: Some(&full_e),
                    bonus: SRC_FULL_BONUS, allow_reverse: false, is_init: false,
                });
            }
            if let Some((s, hl)) = run_best(&py_sources, q_chars, qchars, dp_prev, dp_cur, par, boundary_prev, boundary_cur) {
                if s > best { best = s; best_hl = hl; }
            }
        }

        if best == i32::MIN { None } else { Some((best, best_hl)) }
    })
}

#[allow(clippy::too_many_arguments)]
fn run_best(
    sources: &[Source],
    q_chars: &[char],
    qchars: &mut Vec<char>,
    dp_prev: &mut Vec<i32>,
    dp_cur: &mut Vec<i32>,
    par: &mut Vec<Vec<usize>>,
    boundary_prev: &mut Vec<bool>,
    boundary_cur: &mut Vec<bool>,
) -> Option<(i32, HashSet<usize>)> {
    let mut best = i32::MIN;
    let mut best_hl: HashSet<usize> = HashSet::new();

    for src in sources {
        qchars.clear();
        qchars.extend(q_chars.iter().copied());

        // 正向
        if let Some((s, idxs)) = run_dp(
            src.chars, qchars, src.char_ends, src.is_init, dp_prev, dp_cur, par, boundary_prev, boundary_cur,
        ) {
            let hl: HashSet<usize> = idxs.iter().filter_map(|&i| src.map.get(i).copied())
                .filter(|&o| o != usize::MAX)
                .collect();
            let total = s + origin_bonus(src, &hl);
            if total > best { best = total; best_hl = hl; }
        }

        // 反向（仅原文）：词序反转、词内保序
        if src.allow_reverse {
            let (rev_t, rev_map) = reorder_words(src.chars, src.map);
            if !(rev_t.len() == src.chars.len() && !src.chars.contains(&' ')) {
                qchars.reverse();
                if let Some((s, idxs)) = run_dp(
                    &rev_t, qchars, src.char_ends, src.is_init, dp_prev, dp_cur, par, boundary_prev, boundary_cur,
                ) {
                    let hl: HashSet<usize> = idxs.iter()
                        .filter_map(|&i| rev_map.get(i).copied())
                        .filter(|&o| o != usize::MAX)
                        .collect();
                    let total = s + origin_bonus(src, &hl) + REVERSE_PENALTY;
                    if total > best { best = total; best_hl = hl; }
                }
            }
        }
    }

    if best == i32::MIN { None } else { Some((best, best_hl)) }
}

// 统一 DP 核心。拼音字母沿用 MATCH_BASE；拼音整字奖分档：init=INIT 档、full=FULL 档。
#[allow(clippy::too_many_arguments)]
fn run_dp(
    t_chars: &[char],
    q_chars: &[char],
    char_ends: Option<&[bool]>,
    is_init: bool,
    dp_prev: &mut Vec<i32>,
    dp_cur: &mut Vec<i32>,
    par: &mut Vec<Vec<usize>>,
    boundary_prev: &mut Vec<bool>,
    boundary_cur: &mut Vec<bool>,
) -> Option<(i32, Vec<usize>)> {
    let is_pinyin = char_ends.is_some();
    let word_bonus = if is_pinyin {
        if is_init { PINYIN_INIT_WORD_BONUS } else { PINYIN_FULL_WORD_BONUS }
    } else { 0 };

    let qlen = q_chars.len();
    if qlen == 0 { return Some((0, Vec::new())); }
    if !quick_contains_chars(t_chars, q_chars) { return None; }
    let tlen = t_chars.len();
    if qlen > tlen { return None; }

    dp_prev.clear(); dp_prev.resize(tlen, i32::MIN);
    dp_cur.clear(); dp_cur.resize(tlen, i32::MIN);
    if par.len() < qlen { par.resize_with(qlen, Vec::new); }
    for i in 0..qlen { par[i].clear(); par[i].resize(tlen, usize::MAX); }
    boundary_prev.clear(); boundary_prev.resize(tlen, false);
    boundary_cur.clear(); boundary_cur.resize(tlen, false);

    let is_boundary = |ti: usize| -> bool {
        ti == 0 || matches!(t_chars[ti - 1], '/' | '\\' | '-' | '_' | '.' | ' ' | ':' | '(' | '[')
    };

    for ti in 0..tlen {
        if is_wall(t_chars[ti]) { continue; }
        if t_chars[ti].eq_ignore_ascii_case(&q_chars[0]) {
            let mut s = MATCH_BASE;
            if !is_pinyin && t_chars[ti] == q_chars[0] { s += EXACT_BONUS; }
            if is_boundary(ti) { s += BOUNDARY_BONUS; }
            if is_pinyin && char_ends.and_then(|e| e.get(ti)).copied().unwrap_or(false) {
                s += word_bonus;
            }
            dp_prev[ti] = s;
            boundary_prev[ti] = is_boundary(ti);
        }
    }

    for qi in 1..qlen {
        dp_cur.iter_mut().for_each(|x| *x = i32::MIN);
        boundary_cur.iter_mut().for_each(|x| *x = false);
        let mut best_nc = i32::MIN;
        let mut best_nc_idx = usize::MAX;

        for ti in 0..tlen {
            if ti >= 2 && dp_prev[ti - 2] > i32::MIN && dp_prev[ti - 2] > best_nc {
                best_nc = dp_prev[ti - 2];
                best_nc_idx = ti - 2;
            }
            if ti >= 1 && is_wall(t_chars[ti - 1]) {
                best_nc = i32::MIN;
                best_nc_idx = usize::MAX;
            }
            if is_wall(t_chars[ti]) { continue; }
            if !t_chars[ti].eq_ignore_ascii_case(&q_chars[qi]) { continue; }

            let mut best = i32::MIN;
            let mut best_p = usize::MAX;

            if ti >= 1 && dp_prev[ti - 1] > i32::MIN && !is_wall(t_chars[ti - 1]) {
                let mut s = dp_prev[ti - 1] + CONTIGUOUS_BONUS;
                if !is_pinyin && t_chars[ti] == q_chars[qi] { s += EXACT_BONUS; }
                if is_boundary(ti) {
                    s += BOUNDARY_BONUS;
                    if !is_pinyin && boundary_prev[ti - 1] { s += CONTIGUOUS_BONUS; }
                }
                if s > best { best = s; best_p = ti - 1; }
            }

            if best_nc > i32::MIN && !is_wall(t_chars[ti - 1]) {
                let mut s = best_nc - GAP_PENALTY;
                if !is_pinyin && t_chars[ti] == q_chars[qi] { s += EXACT_BONUS; }
                if is_boundary(ti) { s += BOUNDARY_BONUS; }
                if s > best { best = s; best_p = best_nc_idx; }
            }

            if best > i32::MIN {
                if is_pinyin && char_ends.and_then(|e| e.get(ti)).copied().unwrap_or(false) {
                    best += word_bonus;
                }
                dp_cur[ti] = best;
                par[qi][ti] = best_p;
                boundary_cur[ti] = is_boundary(ti);
            }
        }
        std::mem::swap(dp_prev, dp_cur);
        boundary_prev.clear();
        boundary_prev.extend_from_slice(boundary_cur);
    }

    let last = qlen - 1;
    let mut best_score = i32::MIN;
    let mut best_end = usize::MAX;
    for ti in 0..tlen {
        if dp_prev[ti] > best_score { best_score = dp_prev[ti]; best_end = ti; }
    }
    if best_end == usize::MAX { return None; }

    let mut highlights = Vec::with_capacity(qlen);
    highlights.push(best_end);
    let mut ti = best_end;
    for qi in (1..=last).rev() {
        ti = par[qi][ti];
        if ti == usize::MAX { return None; }
        highlights.push(ti);
    }
    highlights.reverse();
    Some((best_score, highlights))
}

fn init_chars(data: &PinyinData) -> Vec<char> { data.init.chars().collect() }
fn init_map_vec(data: &PinyinData) -> Vec<usize> { data.init_map.clone() }
fn init_ends(data: &PinyinData) -> Vec<bool> { data.init_is_char_end.clone() }
fn full_chars(data: &PinyinData) -> Vec<char> { data.full.chars().collect() }
fn full_map_vec(data: &PinyinData) -> Vec<usize> { data.full_map.clone() }
fn full_ends(data: &PinyinData) -> Vec<bool> { data.full_is_char_end.clone() }

#[cfg(test)]
mod tests {
    use super::*;
    fn dp(t: &str, q: &str, ends: &[bool]) -> Option<(i32, Vec<usize>)> {
        let tc: Vec<char> = t.chars().collect();
        let qc: Vec<char> = q.chars().collect();
        let (mut a, mut b, mut p, mut bp, mut bc) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        run_dp(&tc, &qc, Some(ends), false, &mut a, &mut b, &mut p, &mut bp, &mut bc)
    }
    const XH: &[bool] = &[false,false,false,true,false,false,false,false,true]; // xing|hang
    const ZW: &[bool] = &[false,false,false,false,true,false,false,false,true]; // zhong|wen
    #[test] fn wall_blocks_gap2() {
        assert!(dp("xing\u{1}hang", "xag", XH).is_none());
        assert!(dp("zhong\u{1}wen", "ze", ZW).is_none());
    }
    #[test] fn wall_blocks_gap1() {
        assert!(dp("xing\u{1}hang", "xhg", XH).is_none());
        assert!(dp("zhong\u{1}wen", "zw", ZW).is_none());
    }
    #[test] fn legal_pinyin_survives() {
        assert!(dp("xing\u{1}hang", "xing", XH).is_some());
        assert!(dp("xing\u{1}hang", "hang", XH).is_some());
        assert!(dp("xing\u{1}hang", "xg", XH).is_some());
    }
}
