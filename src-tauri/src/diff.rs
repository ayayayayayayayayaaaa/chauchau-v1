use serde::{Deserialize, Serialize};
use similar::{Algorithm, ChangeTag, TextDiff};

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
    /// 原文 A 的 UTF-16 偏移：B 完整内容对应到 A 的结束位置；非前缀或为空时为 None
    pub cut_pos_a: Option<usize>,
}

struct NormalizedText {
    norm: String,
    /// map[norm_char_idx] = (orig_u16_from, orig_u16_to)
    map: Vec<(usize, usize)>,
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
    let mut map = Vec::with_capacity(text.chars().count());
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
        map.push((u16_from, u16_to));
    }
    char_to_byte.push(norm.len());

    NormalizedText {
        norm,
        map,
        char_to_byte,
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

fn char_range_to_byte_range(nt: &NormalizedText, range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let max_char = nt.map.len();
    let s = range.start.min(max_char);
    let e = range.end.min(max_char).max(s);
    nt.char_to_byte[s]..nt.char_to_byte[e]
}

fn split_norm_blocks_chars(chars: &[char], ign_blank: bool) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (i, ch) in chars.iter().enumerate() {
        let len = i - start + 1;
        let is_break = if !ign_blank {
            *ch == '\n'
        } else {
            matches!(*ch, '。' | '！' | '？' | '；' | '：' | '.' | '!' | '?') || len >= 200
        };
        if is_break {
            ranges.push(start..i + 1);
            start = i + 1;
        }
    }
    if start < chars.len() {
        ranges.push(start..chars.len());
    }
    ranges
}

fn run_char_diff_on_range(
    norm_a: &NormalizedText,
    norm_b: &NormalizedText,
    a_char_range: std::ops::Range<usize>,
    b_char_range: std::ops::Range<usize>,
    ranges_a: &mut Vec<RangeSpan>,
    ranges_b: &mut Vec<RangeSpan>,
    diff_id: &mut usize,
    b_total_chars: usize,
    b_consumed: &mut usize,
    a_consumed: &mut usize,
    matched_any: &mut bool,
    leading_delete_before_match: &mut bool,
    cut_norm_a_end: &mut Option<usize>,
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
                *matched_any = true;
                if in_diff_block {
                    *diff_id += 1;
                    in_diff_block = false;
                }
                idx_a += len;
                idx_b += len;
                if *b_consumed < b_total_chars {
                    let prev_b = *b_consumed;
                    *b_consumed = (*b_consumed + len).min(b_total_chars);
                    let delta_b = *b_consumed - prev_b;
                    *a_consumed += delta_b;
                    if *b_consumed >= b_total_chars && cut_norm_a_end.is_none() {
                        *cut_norm_a_end = Some(*a_consumed);
                    }
                }
            }
            ChangeTag::Delete => {
                if !*matched_any && *b_consumed == 0 {
                    *leading_delete_before_match = true;
                }
                in_diff_block = true;
                if let Some((from, to)) = map_span(norm_a, idx_a, idx_a + len) {
                    push_or_merge(ranges_a, from, to, "del", *diff_id);
                }
                idx_a += len;
                if *b_consumed < b_total_chars {
                    *a_consumed += len;
                }
            }
            ChangeTag::Insert => {
                in_diff_block = true;
                if let Some((from, to)) = map_span(norm_b, idx_b, idx_b + len) {
                    push_or_merge(ranges_b, from, to, "ins", *diff_id);
                }
                idx_b += len;
                if *b_consumed < b_total_chars {
                    *b_consumed = (*b_consumed + len).min(b_total_chars);
                    if *b_consumed >= b_total_chars && cut_norm_a_end.is_none() {
                        *cut_norm_a_end = Some(*a_consumed);
                    }
                }
            }
        }
    }
    if in_diff_block {
        *diff_id += 1;
    }
}

fn flush_diff_block(
    norm_a: &NormalizedText,
    norm_b: &NormalizedText,
    a_range: std::ops::Range<usize>,
    b_range: std::ops::Range<usize>,
    ranges_a: &mut Vec<RangeSpan>,
    ranges_b: &mut Vec<RangeSpan>,
    diff_id: &mut usize,
    len_b: usize,
    b_consumed: &mut usize,
    a_consumed: &mut usize,
    matched_any: &mut bool,
    leading_delete_before_match: &mut bool,
    cut_norm_a_end: &mut Option<usize>,
) {
    let b_span = b_range.end.saturating_sub(b_range.start);
    let a_span = a_range.end.saturating_sub(a_range.start);
    if a_span == 0 && b_span == 0 {
        return;
    }

    if a_span.saturating_mul(b_span) > 10_000_000 {
        if let Some((from, to)) = map_span(norm_a, a_range.start, a_range.end) {
            push_or_merge(ranges_a, from, to, "del", *diff_id);
        }
        if let Some((from, to)) = map_span(norm_b, b_range.start, b_range.end) {
            push_or_merge(ranges_b, from, to, "ins", *diff_id);
        }
        *diff_id += 1;
        if *b_consumed < len_b {
            *b_consumed = (*b_consumed + b_span).min(len_b);
            *a_consumed += a_span;
            if *b_consumed >= len_b && cut_norm_a_end.is_none() {
                *cut_norm_a_end = Some(*a_consumed);
            }
        }
    } else {
        run_char_diff_on_range(
            norm_a,
            norm_b,
            a_range,
            b_range,
            ranges_a,
            ranges_b,
            diff_id,
            len_b,
            b_consumed,
            a_consumed,
            matched_any,
            leading_delete_before_match,
            cut_norm_a_end,
        );
    }
}

#[tauri::command]
pub fn run_diff(req_id: u64, a: String, b: String, opts: DiffOptions) -> Result<DiffResult, String> {
    let t0 = std::time::Instant::now();

    let norm_a = normalize_with_map(&a, &opts);
    let norm_b = normalize_with_map(&b, &opts);

    let len_a = norm_a.map.len();
    let len_b = norm_b.map.len();

    let mut ranges_a = Vec::new();
    let mut ranges_b = Vec::new();
    let mut diff_id = 0usize;

    let mut b_consumed = 0usize;
    let mut a_consumed = 0usize;
    let mut matched_any = false;
    let mut leading_delete_before_match = false;
    let mut cut_norm_a_end: Option<usize> = None;

    if len_a <= CHAR_DIFF_THRESHOLD && len_b <= CHAR_DIFF_THRESHOLD {
        run_char_diff_on_range(
            &norm_a,
            &norm_b,
            0..len_a,
            0..len_b,
            &mut ranges_a,
            &mut ranges_b,
            &mut diff_id,
            len_b,
            &mut b_consumed,
            &mut a_consumed,
            &mut matched_any,
            &mut leading_delete_before_match,
            &mut cut_norm_a_end,
        );
    } else {
        let chars_a: Vec<char> = norm_a.norm.chars().collect();
        let chars_b: Vec<char> = norm_b.norm.chars().collect();
        let blocks_a = split_norm_blocks_chars(&chars_a, opts.ign_blank);
        let blocks_b = split_norm_blocks_chars(&chars_b, opts.ign_blank);

        let keys_a: Vec<&str> = blocks_a
            .iter()
            .map(|r| &norm_a.norm[char_range_to_byte_range(&norm_a, r.clone())])
            .collect();
        let keys_b: Vec<&str> = blocks_b
            .iter()
            .map(|r| &norm_b.norm[char_range_to_byte_range(&norm_b, r.clone())])
            .collect();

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

        for change in block_diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Equal => {
                    if in_diff {
                        flush_diff_block(
                            &norm_a,
                            &norm_b,
                            a_start..a_end,
                            b_start..b_end,
                            &mut ranges_a,
                            &mut ranges_b,
                            &mut diff_id,
                            len_b,
                            &mut b_consumed,
                            &mut a_consumed,
                            &mut matched_any,
                            &mut leading_delete_before_match,
                            &mut cut_norm_a_end,
                        );
                        in_diff = false;
                    }
                    matched_any = true;
                    if let (Some(ra), Some(rb)) = (blocks_a.get(bi_a), blocks_b.get(bi_b)) {
                        if b_consumed < len_b {
                            let b_len = rb.end - rb.start;
                            let a_len = ra.end - ra.start;
                            b_consumed = (b_consumed + b_len).min(len_b);
                            a_consumed += a_len;
                            if b_consumed >= len_b && cut_norm_a_end.is_none() {
                                cut_norm_a_end = Some(a_consumed);
                            }
                        }
                    }
                    bi_a = (bi_a + 1).min(blocks_a.len());
                    bi_b = (bi_b + 1).min(blocks_b.len());
                }
                ChangeTag::Delete => {
                    if !matched_any && b_consumed == 0 {
                        leading_delete_before_match = true;
                    }
                    if !in_diff {
                        in_diff = true;
                        a_start = blocks_a.get(bi_a).map(|r| r.start).unwrap_or(len_a);
                        a_end = a_start;
                        b_start = blocks_b.get(bi_b).map(|r| r.start).unwrap_or(len_b);
                        b_end = b_start;
                    }
                    if let Some(r) = blocks_a.get(bi_a) {
                        a_end = r.end;
                        bi_a += 1;
                    }
                }
                ChangeTag::Insert => {
                    if !in_diff {
                        in_diff = true;
                        a_start = blocks_a.get(bi_a).map(|r| r.start).unwrap_or(len_a);
                        a_end = a_start;
                        b_start = blocks_b.get(bi_b).map(|r| r.start).unwrap_or(len_b);
                        b_end = b_start;
                    }
                    if let Some(r) = blocks_b.get(bi_b) {
                        b_end = r.end;
                        bi_b += 1;
                    }
                }
            }
        }
        if in_diff {
            flush_diff_block(
                &norm_a,
                &norm_b,
                a_start..a_end,
                b_start..b_end,
                &mut ranges_a,
                &mut ranges_b,
                &mut diff_id,
                len_b,
                &mut b_consumed,
                &mut a_consumed,
                &mut matched_any,
                &mut leading_delete_before_match,
                &mut cut_norm_a_end,
            );
        }
    }

    let cut_pos_a = if b.trim().is_empty() || len_b == 0 || !matched_any || leading_delete_before_match {
        None
    } else if ranges_a.is_empty() && ranges_b.is_empty() {
        Some(norm_a.total_u16)
    } else if let Some(end_idx) =
        cut_norm_a_end.or_else(|| (b_consumed >= len_b && a_consumed > 0).then_some(a_consumed))
    {
        let clamped = end_idx.min(norm_a.map.len());
        if clamped == 0 {
            None
        } else {
            Some(norm_a.map[clamped - 1].1)
        }
    } else {
        None
    };

    Ok(DiffResult {
        req_id,
        ranges_a,
        ranges_b,
        diff_count: diff_id,
        ms: t0.elapsed().as_millis(),
        cut_pos_a,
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
    fn test_cut_pos_a_prefix_and_non_prefix() {
        let a = "第一章内容。第二章内容。".to_string();
        let b_prefix = "第一章内容。".to_string();
        let res_ok = run_diff(1, a.clone(), b_prefix, default_opts()).unwrap();
        assert_eq!(res_ok.cut_pos_a, Some("第一章内容。".encode_utf16().count()));

        let b_mid = "第二章内容。".to_string();
        let res_no = run_diff(2, a, b_mid, default_opts()).unwrap();
        assert_eq!(res_no.cut_pos_a, None);
    }

    #[test]
    fn test_emoji_utf16_offset() {
        let a = "😀甲".to_string();
        let b = "😀乙".to_string();
        let res = run_diff(3, a, b, default_opts()).unwrap();
        assert_eq!(res.diff_count, 1);
        assert_eq!(res.ranges_a[0].from, 2);
        assert_eq!(res.ranges_a[0].to, 3);
    }

    #[test]
    fn test_crlf_defense() {
        let a = "第一行\r\n第二行".to_string();
        let b = "第一行\n第二行".to_string();
        let res_ign = run_diff(4, a, b, default_opts()).unwrap();
        assert_eq!(res_ign.diff_count, 0);
    }
}
