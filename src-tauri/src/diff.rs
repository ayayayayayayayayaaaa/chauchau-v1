use serde::{Deserialize, Serialize};
use similar::{Algorithm, ChangeTag, DiffTag, TextDiff};

/// 超过该归一化字符数时，自动切为「Patience 块级对齐 + 块内字符级 Myers」
const CHAR_DIFF_THRESHOLD: usize = 40_000;

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DiffOptions {
    pub ign_all_space: bool,
    pub ign_blank: bool,
    /// "off" | "alnum" | "all"
    pub fw_mode: String,
}

#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RangeSpan {
    /// 原文 UTF-16 起始偏移（直接对应 CM6 view.state.doc 索引）
    pub from: usize,
    /// 原文 UTF-16 结束偏移（保证 from <= to）
    pub to: usize,
    /// "del" | "ins"
    pub kind: String,
    pub diff_id: usize,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DiffResult {
    pub req_id: u64,
    pub ranges_a: Vec<RangeSpan>,
    pub ranges_b: Vec<RangeSpan>,
    pub diff_count: usize,
    pub ms: u128,
}

struct NormalizedText {
    norm: String,
    map: Vec<(usize, usize)>,
    total_u16: usize,
}

fn convert_fullwidth(ch: char, mode: &str) -> char {
    let code = ch as u32;
    match mode {
        "alnum" => {
            let is_digit = (0xFF10..=0xFF19).contains(&code);
            let is_upper = (0xFF21..=0xFF3A).contains(&code);
            let is_lower = (0xFF41..=0xFF5A).contains(&code);
            if is_digit || is_upper || is_lower {
                char::from_u32(code - 0xFEE0).unwrap_or(ch)
            } else {
                ch
            }
        }
        "all" if (0xFF01..=0xFF5E).contains(&code) => {
            char::from_u32(code - 0xFEE0).unwrap_or(ch)
        }
        _ => ch,
    }
}

fn normalize_with_map(text: &str, opts: &DiffOptions) -> NormalizedText {
    let mut norm = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.chars().count());
    let mut u16_pos = 0usize;

    for ch in text.chars() {
        let u16_len = ch.len_utf16();
        let u16_from = u16_pos;
        let u16_to = u16_pos + u16_len;
        u16_pos = u16_to;

        let c = convert_fullwidth(ch, &opts.fw_mode);
        let is_space = matches!(c, ' ' | '\u{3000}' | '\t');
        let is_blank = matches!(c, '\r' | '\n');

        if (opts.ign_all_space && is_space) || (opts.ign_blank && is_blank) {
            continue;
        }

        norm.push(c);
        map.push((u16_from, u16_to));
    }

    NormalizedText {
        norm,
        map,
        total_u16: u16_pos,
    }
}

fn map_span(nt: &NormalizedText, start_idx: usize, end_idx: usize) -> Option<(usize, usize)> {
    if start_idx >= end_idx || nt.map.is_empty() {
        return None;
    }
    let last_idx = end_idx.saturating_sub(1).min(nt.map.len() - 1);
    let from = nt.map[start_idx.min(nt.map.len() - 1)].0;
    let to = nt.map[last_idx].1;
    if from < to && to <= nt.total_u16 {
        Some((from, to))
    } else {
        None
    }
}

fn push_or_merge(spans: &mut Vec<RangeSpan>, from: usize, to: usize, kind: &str, diff_id: usize) {
    if from >= to {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.kind == kind && last.diff_id == diff_id {
            last.to = last.to.max(to);
            return;
        }
    }
    spans.push(RangeSpan {
        from,
        to,
        kind: kind.to_string(),
        diff_id,
    });
}

fn run_char_diff_on_range(
    norm_a: &NormalizedText,
    norm_b: &NormalizedText,
    a_range: std::ops::Range<usize>,
    b_range: std::ops::Range<usize>,
    chars_a: &[char],
    chars_b: &[char],
    ranges_a: &mut Vec<RangeSpan>,
    ranges_b: &mut Vec<RangeSpan>,
    diff_id: &mut usize,
) {
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .diff_slices(&chars_a[a_range.clone()], &chars_b[b_range.clone()]);

    let mut idx_a = a_range.start;
    let mut idx_b = b_range.start;
    let mut in_diff_block = false;

    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                if in_diff_block {
                    *diff_id += 1;
                    in_diff_block = false;
                }
                idx_a += len;
                idx_b += len;
            }
            ChangeTag::Delete => {
                in_diff_block = true;
                if let Some((from, to)) = map_span(norm_a, idx_a, idx_a + len) {
                    push_or_merge(ranges_a, from, to, "del", *diff_id);
                }
                idx_a += len;
            }
            ChangeTag::Insert => {
                in_diff_block = true;
                if let Some((from, to)) = map_span(norm_b, idx_b, idx_b + len) {
                    push_or_merge(ranges_b, from, to, "ins", *diff_id);
                }
                idx_b += len;
            }
        }
    }
    if in_diff_block {
        *diff_id += 1;
    }
}

fn split_norm_blocks<'a>(
    chars: &'a [char],
    ign_blank: bool,
) -> Vec<(&'a [char], std::ops::Range<usize>)> {
    let mut blocks = Vec::new();
    let mut start = 0usize;
    for (i, ch) in chars.iter().enumerate() {
        let len = i - start + 1;
        let is_break = if !ign_blank {
            *ch == '\n'
        } else {
            matches!(*ch, '。' | '！' | '？' | '；' | '：' | '.' | '!' | '?') || len >= 200
        };
        if is_break {
            blocks.push((&chars[start..=i], start..i + 1));
            start = i + 1;
        }
    }
    if start < chars.len() {
        blocks.push((&chars[start..], start..chars.len()));
    }
    blocks
}

#[tauri::command]
pub fn run_diff(req_id: u64, a: String, b: String, opts: DiffOptions) -> Result<DiffResult, String> {
    let t0 = std::time::Instant::now();

    let norm_a = normalize_with_map(&a, &opts);
    let norm_b = normalize_with_map(&b, &opts);

    let chars_a: Vec<char> = norm_a.norm.chars().collect();
    let chars_b: Vec<char> = norm_b.norm.chars().collect();

    let mut ranges_a = Vec::new();
    let mut ranges_b = Vec::new();
    let mut diff_id = 0usize;

    let use_block_fallback =
        chars_a.len() > CHAR_DIFF_THRESHOLD || chars_b.len() > CHAR_DIFF_THRESHOLD;

    if !use_block_fallback {
        run_char_diff_on_range(
            &norm_a,
            &norm_b,
            0..chars_a.len(),
            0..chars_b.len(),
            &chars_a,
            &chars_b,
            &mut ranges_a,
            &mut ranges_b,
            &mut diff_id,
        );
    } else {
        let blocks_a = split_norm_blocks(&chars_a, opts.ign_blank);
        let blocks_b = split_norm_blocks(&chars_b, opts.ign_blank);
        let keys_a: Vec<&[char]> = blocks_a.iter().map(|(s, _)| *s).collect();
        let keys_b: Vec<&[char]> = blocks_b.iter().map(|(s, _)| *s).collect();

        let block_diff = TextDiff::configure()
            .algorithm(Algorithm::Patience)
            .diff_slices(&keys_a, &keys_b);

        for op in block_diff.ops() {
            if op.tag() == DiffTag::Equal {
                continue;
            }
            let a_start = if op.old_range().start < blocks_a.len() {
                blocks_a[op.old_range().start].1.start
            } else {
                chars_a.len()
            };
            let a_end = if op.old_range().end > 0 && op.old_range().end <= blocks_a.len() {
                blocks_a[op.old_range().end - 1].1.end
            } else {
                a_start
            };
            let b_start = if op.new_range().start < blocks_b.len() {
                blocks_b[op.new_range().start].1.start
            } else {
                chars_b.len()
            };
            let b_end = if op.new_range().end > 0 && op.new_range().end <= blocks_b.len() {
                blocks_b[op.new_range().end - 1].1.end
            } else {
                b_start
            };

            if (a_end - a_start).saturating_mul(b_end - b_start) > 10_000_000 {
                if let Some((from, to)) = map_span(&norm_a, a_start, a_end) {
                    push_or_merge(&mut ranges_a, from, to, "del", diff_id);
                }
                if let Some((from, to)) = map_span(&norm_b, b_start, b_end) {
                    push_or_merge(&mut ranges_b, from, to, "ins", diff_id);
                }
                diff_id += 1;
            } else {
                run_char_diff_on_range(
                    &norm_a,
                    &norm_b,
                    a_start..a_end,
                    b_start..b_end,
                    &chars_a,
                    &chars_b,
                    &mut ranges_a,
                    &mut ranges_b,
                    &mut diff_id,
                );
            }
        }
    }

    Ok(DiffResult {
        req_id,
        ranges_a,
        ranges_b,
        diff_count: diff_id,
        ms: t0.elapsed().as_millis(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_opts() -> DiffOptions {
        DiffOptions {
            ign_all_space: true,
            ign_blank: true,
            fw_mode: "alnum".to_string(),
        }
    }

    #[test]
    fn test_ignore_space_and_fullwidth() {
        let a = "编号：ＡＢＣ－１２３\n日本語 テスト".to_string();
        let b = "编号：ABC－123\n日本語 テスト".to_string();
        let res = run_diff(1, a, b, default_opts()).unwrap();
        assert_eq!(res.diff_count, 0);
        assert!(res.ranges_a.is_empty());
        assert!(res.ranges_b.is_empty());
    }

    #[test]
    fn test_emoji_utf16_offset() {
        let a = "😀甲".to_string();
        let b = "😀乙".to_string();
        let res = run_diff(2, a, b, default_opts()).unwrap();
        assert_eq!(res.diff_count, 1);
        assert_eq!(res.ranges_a[0].from, 2);
        assert_eq!(res.ranges_a[0].to, 3);
        assert_eq!(res.ranges_b[0].from, 2);
        assert_eq!(res.ranges_b[0].to, 3);
    }

    #[test]
    fn test_middle_space_diff_and_merge() {
        let a = "foo  bar1\nend".to_string();
        let b = "foo bar2\nend".to_string();
        let res = run_diff(3, a, b, default_opts()).unwrap();
        assert_eq!(res.diff_count, 1);
        assert_eq!(res.ranges_a[0].from, 8);
        assert_eq!(res.ranges_a[0].to, 9);
        assert_eq!(res.ranges_b[0].from, 7);
        assert_eq!(res.ranges_b[0].to, 8);
    }

    #[test]
    fn test_crlf_defense() {
        let a = "第一行\r\n第二行".to_string();
        let b = "第一行\n第二行".to_string();

        let res_ign = run_diff(10, a.clone(), b.clone(), default_opts()).unwrap();
        assert_eq!(res_ign.diff_count, 0);

        let strict_opts = DiffOptions {
            ign_all_space: false,
            ign_blank: false,
            fw_mode: "off".to_string(),
        };
        let res_strict = run_diff(11, a, b, strict_opts).unwrap();
        assert_eq!(res_strict.diff_count, 1);
        assert_eq!(res_strict.ranges_a[0].from, 3);
        assert_eq!(res_strict.ranges_a[0].to, 4);
    }

    #[test]
    #[ignore]
    fn bench_diff_sizes() {
        for ign_blank in [true, false] {
            let opts = DiffOptions {
                ign_all_space: true,
                ign_blank,
                fw_mode: "alnum".to_string(),
            };
            for size in [10_000usize, 50_000, 100_000, 200_000] {
                let mut a = String::with_capacity(size * 3);
                let mut b = String::with_capacity(size * 3);
                let mut a_len = 0usize;
                let mut idx = 0usize;
                while a_len < size {
                    let line_a = format!("第{}条：中日混合校对测试内容 ABC-{}。\n", idx, idx * 7);
                    let line_b = if idx % 150 == 0 {
                        format!("第{}条：中日混合校对修订内容 ABC-{}！\n", idx, idx * 7 + 1)
                    } else {
                        line_a.clone()
                    };
                    a.push_str(&line_a);
                    b.push_str(&line_b);
                    a_len += line_a.chars().count();
                    idx += 1;
                }
                let res = run_diff(99, a, b, opts.clone()).unwrap();
                println!(
                    "[bench ign_blank={} {} chars] {} ms, diffs={}",
                    ign_blank, size, res.ms, res.diff_count
                );
            }
        }
    }
}