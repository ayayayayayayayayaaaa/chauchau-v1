use serde::{Deserialize, Serialize};
use similar::{Algorithm, ChangeTag, TextDiff};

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
    pub from: usize,
    pub to: usize,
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
    /// 归一化字符序号 -> 原文 UTF-16 (from, to)
    u16_map: Vec<(usize, usize)>,
    /// 归一化字符序号 -> norm 中该字符的 UTF-8 字节起始偏移（末尾补 norm.len()）
    char_to_byte: Vec<usize>,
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
    let mut u16_map = Vec::with_capacity(text.chars().count());
    let mut char_to_byte = Vec::with_capacity(text.chars().count() + 1);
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

        char_to_byte.push(norm.len());
        norm.push(c);
        u16_map.push((u16_from, u16_to));
    }
    char_to_byte.push(norm.len());

    NormalizedText {
        norm,
        u16_map,
        char_to_byte,
        total_u16: u16_pos,
    }
}

fn map_span(nt: &NormalizedText, start_idx: usize, end_idx: usize) -> Option<(usize, usize)> {
    if start_idx >= end_idx || nt.u16_map.is_empty() {
        return None;
    }
    let last_idx = end_idx.saturating_sub(1).min(nt.u16_map.len() - 1);
    let from = nt.u16_map[start_idx.min(nt.u16_map.len() - 1)].0;
    let to = nt.u16_map[last_idx].1;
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

fn char_range_to_byte_range(nt: &NormalizedText, range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let max_char = nt.u16_map.len();
    let s = range.start.min(max_char);
    let e = range.end.min(max_char).max(s);
    nt.char_to_byte[s]..nt.char_to_byte[e]
}

fn run_char_diff_on_range(
    norm_a: &NormalizedText,
    norm_b: &NormalizedText,
    a_char_range: std::ops::Range<usize>,
    b_char_range: std::ops::Range<usize>,
    ranges_a: &mut Vec<RangeSpan>,
    ranges_b: &mut Vec<RangeSpan>,
    diff_id: &mut usize,
) {
    let bytes_a = char_range_to_byte_range(norm_a, a_char_range.clone());
    let bytes_b = char_range_to_byte_range(norm_b, b_char_range.clone());

    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .diff_chars(&norm_a.norm[bytes_a], &norm_b.norm[bytes_b]);

    let mut idx_a = a_char_range.start;
    let mut idx_b = b_char_range.start;
    let mut in_diff_block = false;

    for change in diff.iter_all_changes() {
        let len = change.value().chars().count();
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

fn split_norm_blocks(norm: &str, u16_len: usize, ign_blank: bool) -> Vec<(String, std::ops::Range<usize>)> {
    let mut blocks = Vec::new();
    let mut buf = String::new();
    let mut start_char = 0usize;
    let mut cur_char = 0usize;

    for ch in norm.chars() {
        buf.push(ch);
        cur_char += 1;
        let is_break = if !ign_blank {
            ch == '\n'
        } else {
            matches!(ch, '。' | '！' | '？' | '；' | '：' | '.' | '!' | '?')
                || (cur_char - start_char) >= 200
        };
        if is_break {
            blocks.push((std::mem::take(&mut buf), start_char..cur_char));
            start_char = cur_char;
        }
    }
    if !buf.is_empty() {
        blocks.push((buf, start_char..u16_len.max(cur_char)));
    }
    blocks
}

#[tauri::command]
pub fn run_diff(req_id: u64, a: String, b: String, opts: DiffOptions) -> Result<DiffResult, String> {
    let t0 = std::time::Instant::now();

    let norm_a = normalize_with_map(&a, &opts);
    let norm_b = normalize_with_map(&b, &opts);

    let len_a = norm_a.u16_map.len();
    let len_b = norm_b.u16_map.len();

    let mut ranges_a = Vec::new();
    let mut ranges_b = Vec::new();
    let mut diff_id = 0usize;

    if len_a <= CHAR_DIFF_THRESHOLD && len_b <= CHAR_DIFF_THRESHOLD {
        run_char_diff_on_range(
            &norm_a,
            &norm_b,
            0..len_a,
            0..len_b,
            &mut ranges_a,
            &mut ranges_b,
            &mut diff_id,
        );
    } else {
        let blocks_a = split_norm_blocks(&norm_a.norm, len_a, opts.ign_blank);
        let blocks_b = split_norm_blocks(&norm_b.norm, len_b, opts.ign_blank);
        let keys_a: Vec<&str> = blocks_a.iter().map(|(s, _)| s.as_str()).collect();
        let keys_b: Vec<&str> = blocks_b.iter().map(|(s, _)| s.as_str()).collect();

        let block_diff = TextDiff::configure()
            .algorithm(Algorithm::Patience)
            .diff_slices(&keys_a, &keys_b);

        let mut bi_a = 0usize;
        let mut bi_b = 0usize;
        let mut in_diff = false;
        let mut a_start = 0usize;
        let mut a_end = 0usize;
        let mut b_start = 0usize;
        let mut b_end = 0usize;

        let flush_block = |diff_id: &mut usize,
                           ranges_a: &mut Vec<RangeSpan>,
                           ranges_b: &mut Vec<RangeSpan>,
                           a_r: std::ops::Range<usize>,
                           b_r: std::ops::Range<usize>| {
            if a_r.start >= a_r.end && b_r.start >= b_r.end {
                return;
            }
            if (a_r.end - a_r.start).saturating_mul(b_r.end - b_r.start) > 10_000_000 {
                if let Some((from, to)) = map_span(&norm_a, a_r.start, a_r.end) {
                    push_or_merge(ranges_a, from, to, "del", *diff_id);
                }
                if let Some((from, to)) = map_span(&norm_b, b_r.start, b_r.end) {
                    push_or_merge(ranges_b, from, to, "ins", *diff_id);
                }
                *diff_id += 1;
            } else {
                run_char_diff_on_range(
                    &norm_a,
                    &norm_b,
                    a_r,
                    b_r,
                    ranges_a,
                    ranges_b,
                    diff_id,
                );
            }
        };

        for change in block_diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Equal => {
                    if in_diff {
                        flush_block(&mut diff_id, &mut ranges_a, &mut ranges_b, a_start..a_end, b_start..b_end);
                        in_diff = false;
                    }
                    if bi_a < blocks_a.len() {
                        bi_a += 1;
                    }
                    if bi_b < blocks_b.len() {
                        bi_b += 1;
                    }
                }
                ChangeTag::Delete => {
                    if !in_diff {
                        in_diff = true;
                        a_start = blocks_a.get(bi_a).map(|(_, r)| r.start).unwrap_or(len_a);
                        a_end = a_start;
                        b_start = blocks_b.get(bi_b).map(|(_, r)| r.start).unwrap_or(len_b);
                        b_end = b_start;
                    }
                    if let Some((_, r)) = blocks_a.get(bi_a) {
                        a_end = r.end;
                        bi_a += 1;
                    }
                }
                ChangeTag::Insert => {
                    if !in_diff {
                        in_diff = true;
                        a_start = blocks_a.get(bi_a).map(|(_, r)| r.start).unwrap_or(len_a);
                        a_end = a_start;
                        b_start = blocks_b.get(bi_b).map(|(_, r)| r.start).unwrap_or(len_b);
                        b_end = b_start;
                    }
                    if let Some((_, r)) = blocks_b.get(bi_b) {
                        b_end = r.end;
                        bi_b += 1;
                    }
                }
            }
        }
        if in_diff {
            flush_block(&mut diff_id, &mut ranges_a, &mut ranges_b, a_start..a_end, b_start..b_end);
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
}
