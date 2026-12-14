use crate::model::TorrentFileInfo;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// Decodes raw subtitle file bytes into a UTF-8 `String`, handling BOMs,
/// valid UTF-8, and legacy encodings (with Cyrillic/Windows-1251 fallback).
pub fn decode_subtitle_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (decoded, _, _) = encoding.decode(&bytes[bom_len..]);
        return decoded.into_owned();
    }

    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let guessed = detector.guess(Some(b"ru"), chardetng::Utf8Detection::Deny);
    let encoding = if guessed == encoding_rs::UTF_8 {
        encoding_rs::WINDOWS_1251
    } else {
        guessed
    };

    let (decoded, _, had_errors) = encoding.decode(bytes);
    if had_errors && encoding != encoding_rs::WINDOWS_1251 {
        let (cp1251, _, _) = encoding_rs::WINDOWS_1251.decode(bytes);
        return cp1251.into_owned();
    }

    decoded.into_owned()
}

/// Parses subtitle bytes according to the file extension (`srt`, `ass`, `ssa`),
/// returning cues sorted by `(start_ms, end_ms)`.
pub fn parse_subtitles(bytes: &[u8], ext: &str) -> Vec<SubtitleCue> {
    let decoded = decode_subtitle_bytes(bytes);
    let stripped = decoded.strip_prefix('\u{FEFF}').unwrap_or(&decoded);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");

    let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    let mut cues = match ext.as_str() {
        "srt" => parse_srt(&normalized),
        "ass" | "ssa" => parse_ass(&normalized),
        _ => Vec::new(),
    };

    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    cues
}

fn parse_srt(input: &str) -> Vec<SubtitleCue> {
    let mut cues = Vec::new();
    let mut block_lines: Vec<&str> = Vec::new();

    for line in input.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !block_lines.is_empty() {
                if let Some(cue) = parse_srt_block(&block_lines) {
                    cues.push(cue);
                }
                block_lines.clear();
            }
        } else {
            block_lines.push(line);
        }
    }

    cues
}

fn parse_srt_block(lines: &[&str]) -> Option<SubtitleCue> {
    let (ts_idx, (start_ms, end_ms)) = lines
        .iter()
        .enumerate()
        .find_map(|(idx, line)| parse_srt_timestamp_range(line).map(|range| (idx, range)))?;

    if end_ms < start_ms || ts_idx + 1 >= lines.len() {
        return None;
    }

    let raw_text = lines[ts_idx + 1..].join("\n");
    let cleaned = strip_html_tags(&raw_text);
    let non_empty_lines: Vec<&str> = cleaned
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if non_empty_lines.is_empty() {
        return None;
    }

    Some(SubtitleCue {
        start_ms,
        end_ms,
        text: non_empty_lines.join("\n"),
    })
}

fn parse_srt_timestamp_range(line: &str) -> Option<(u64, u64)> {
    let (start_part, end_part) = line.split_once("-->")?;
    let start_token = start_part.split_whitespace().next()?;
    let end_token = end_part.split_whitespace().next()?;
    let start_ms = parse_timestamp_ms(start_token)?;
    let end_ms = parse_timestamp_ms(end_token)?;
    Some((start_ms, end_ms))
}

fn parse_timestamp_ms(token: &str) -> Option<u64> {
    let token = token.trim();
    let mut parts = token.split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let minutes: u64 = parts.next()?.parse().ok()?;
    let sec_part = parts.next()?;
    if parts.next().is_some() || minutes >= 60 {
        return None;
    }

    let (sec_str, frac_str) = match sec_part.split_once([',', '.']) {
        Some((s, f)) => (s, f),
        None => (sec_part, ""),
    };

    let seconds: u64 = sec_str.parse().ok()?;
    if seconds >= 60 {
        return None;
    }

    let ms = parse_fractional_ms(frac_str)?;
    Some(((hours * 60 + minutes) * 60 + seconds) * 1000 + ms)
}

fn parse_fractional_ms(frac: &str) -> Option<u64> {
    if frac.is_empty() {
        return Some(0);
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let truncated = if frac.len() > 3 { &frac[..3] } else { frac };
    let val: u64 = truncated.parse().ok()?;
    let scaled = match truncated.len() {
        1 => val * 100,
        2 => val * 10,
        _ => val,
    };
    Some(scaled)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        if ch == '<' {
            let rest = &input[idx + 1..];
            let is_tag_start = rest
                .chars()
                .next()
                .is_some_and(|next| next == '/' || next.is_ascii_alphabetic());
            if is_tag_start
                && let Some(rel_end) = rest.find('>')
                && !rest[..rel_end].contains('\n')
            {
                advance_past_byte(&mut chars, idx + 1 + rel_end);
                continue;
            }
        }
        out.push(ch);
    }

    out
}

fn advance_past_byte(
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    end_byte: usize,
) {
    while let Some(&(next_idx, _)) = chars.peek() {
        if next_idx <= end_byte {
            chars.next();
        } else {
            break;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AssEventFormat {
    start_idx: usize,
    end_idx: usize,
    text_idx: usize,
}

impl Default for AssEventFormat {
    fn default() -> Self {
        Self {
            start_idx: 1,
            end_idx: 2,
            text_idx: 9,
        }
    }
}

fn parse_ass(input: &str) -> Vec<SubtitleCue> {
    let mut cues = Vec::new();
    let mut in_events = false;
    let mut format = AssEventFormat::default();

    for raw_line in input.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            in_events = line.eq_ignore_ascii_case("[Events]");
            continue;
        }

        if !in_events {
            continue;
        }

        if let Some(fmt_rest) = strip_ascii_prefix_ignore_case(line, "Format:") {
            if let Some(parsed_fmt) = parse_ass_format(fmt_rest) {
                format = parsed_fmt;
            }
            continue;
        }

        if let Some(dialogue_rest) = strip_ascii_prefix_ignore_case(line, "Dialogue:")
            && let Some(cue) = parse_ass_dialogue(dialogue_rest.trim_start(), format)
        {
            cues.push(cue);
        }
    }

    cues
}

fn strip_ascii_prefix_ignore_case<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let head = line.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&line[prefix.len()..])
    } else {
        None
    }
}

fn parse_ass_format(fmt: &str) -> Option<AssEventFormat> {
    let mut start_idx = None;
    let mut end_idx = None;
    let mut text_idx = None;

    for (idx, col) in fmt.split(',').enumerate() {
        let name = col.trim();
        if name.eq_ignore_ascii_case("Start") {
            start_idx = Some(idx);
        } else if name.eq_ignore_ascii_case("End") {
            end_idx = Some(idx);
        } else if name.eq_ignore_ascii_case("Text") {
            text_idx = Some(idx);
        }
    }

    let start_idx = start_idx?;
    let end_idx = end_idx?;
    let text_idx = text_idx?;
    if start_idx >= text_idx || end_idx >= text_idx {
        return None;
    }

    Some(AssEventFormat {
        start_idx,
        end_idx,
        text_idx,
    })
}

fn parse_ass_dialogue(rest: &str, format: AssEventFormat) -> Option<SubtitleCue> {
    let fields: Vec<&str> = rest.splitn(format.text_idx + 1, ',').collect();
    if fields.len() <= format.text_idx {
        return None;
    }

    let start_ms = parse_timestamp_ms(fields[format.start_idx])?;
    let end_ms = parse_timestamp_ms(fields[format.end_idx])?;
    if end_ms < start_ms {
        return None;
    }

    let cleaned = clean_ass_text(fields[format.text_idx]);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }

    Some(SubtitleCue {
        start_ms,
        end_ms,
        text: trimmed.to_string(),
    })
}

/// Cleans an FFmpeg decoded ASS rect string (`ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`)
/// or plain ASS dialogue text by stripping ASS override tags and normalizing line breaks.
pub fn clean_ass_dialogue_text(raw: &str) -> String {
    let payload = {
        let mut rest = raw;
        let mut comma_count = 0;
        for _ in 0..8 {
            if let Some(idx) = rest.find(',') {
                rest = &rest[idx + 1..];
                comma_count += 1;
            } else {
                break;
            }
        }
        if comma_count == 8 { rest } else { raw }
    };
    let cleaned = clean_ass_text(payload);
    cleaned.trim().to_string()
}

/// Sorts subtitle cues chronologically and removes exact duplicates across segments.
pub fn merge_subtitle_cues(mut cues: Vec<SubtitleCue>) -> Vec<SubtitleCue> {
    cues.sort_by(|a, b| {
        a.start_ms
            .cmp(&b.start_ms)
            .then_with(|| a.end_ms.cmp(&b.end_ms))
            .then_with(|| a.text.cmp(&b.text))
    });
    cues.dedup_by(|a, b| a.text == b.text && a.start_ms.abs_diff(b.start_ms) <= 50 && a.end_ms.abs_diff(b.end_ms) <= 50);
    cues
}

/// Returns the active subtitle cue covering `pos_ms`, if any.
pub fn active_cue_at(cues: &[SubtitleCue], pos_ms: u64) -> Option<&SubtitleCue> {
    cues.iter()
        .rfind(|cue| pos_ms >= cue.start_ms && pos_ms <= cue.end_ms)
}

fn clean_ass_text(input: &str) -> String {
    let stripped = strip_ass_overrides(input);
    let mut out = String::with_capacity(stripped.len());
    let mut chars = stripped.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('N' | 'n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('h') => {
                    chars.next();
                    out.push(' ');
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }

    out
}

fn strip_ass_overrides(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        if ch == '{'
            && let Some(rel_end) = input[idx + 1..].find('}')
        {
            advance_past_byte(&mut chars, idx + 1 + rel_end);
            continue;
        }
        out.push(ch);
    }

    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MatchScore {
    exact_match: bool,
    stem_prefix_match: bool,
    common_token_prefix: usize,
    token_overlap: usize,
    common_char_prefix: usize,
    same_parent: bool,
    sub_token_count: Reverse<usize>,
}

/// Finds the subtitle `file_id` whose stem best matches `video_path`.
pub fn match_best_subtitle(video_path: &Path, subtitles: &[&TorrentFileInfo]) -> Option<usize> {
    let video_stem = video_path.file_stem()?.to_string_lossy().to_lowercase();
    let video_tokens = tokenize(&video_stem);
    let video_token_set: HashSet<&str> = video_tokens.iter().map(String::as_str).collect();
    let video_parent = video_path.parent();

    let mut best: Option<(MatchScore, usize)> = None;

    for sub in subtitles {
        let Some(sub_stem_os) = sub.relative_path.file_stem() else {
            continue;
        };
        let sub_stem = sub_stem_os.to_string_lossy().to_lowercase();
        let sub_tokens = tokenize(&sub_stem);

        let common_token_prefix = video_tokens
            .iter()
            .zip(&sub_tokens)
            .take_while(|(a, b)| a == b)
            .count();

        let token_overlap = video_token_set
            .iter()
            .filter(|tok| sub_tokens.iter().any(|st| st == *tok))
            .count();

        let common_char_prefix = video_stem
            .chars()
            .zip(sub_stem.chars())
            .take_while(|(a, b)| a == b)
            .count();

        if token_overlap == 0 && common_char_prefix < 4 {
            continue;
        }

        let score = MatchScore {
            exact_match: !video_tokens.is_empty() && video_tokens == sub_tokens,
            stem_prefix_match: !video_tokens.is_empty() && sub_tokens.starts_with(&video_tokens),
            common_token_prefix,
            token_overlap,
            common_char_prefix,
            same_parent: video_parent.is_some() && sub.relative_path.parent() == video_parent,
            sub_token_count: Reverse(sub_tokens.len()),
        };

        let is_better = match &best {
            None => true,
            Some((best_score, _)) => score > *best_score,
        };
        if is_better {
            best = Some((score, sub.file_id));
        }
    }

    best.map(|(_, file_id)| file_id)
}

fn tokenize(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Returns references to cues whose text contains `query` (case-insensitive).
pub fn search_cues<'a>(cues: &'a [SubtitleCue], query: &str) -> Vec<&'a SubtitleCue> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return cues.iter().collect();
    }

    cues.iter()
        .filter(|cue| cue.text.to_lowercase().contains(&q))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileKind, TorrentFileInfo};
    use std::path::{Path, PathBuf};

    #[test]
    fn parses_srt_crlf_and_ignores_malformed_blocks() {
        let srt = "1\r\n00:00:01,500 --> 00:00:04,000\r\nHello <i>world</i>!\r\nSecond line\r\n\r\nbad\r\nblock\r\n\r\n2\r\n00:01:02,050 --> 00:01:05,100\r\nNext cue\r\n";
        let cues = parse_subtitles(srt.as_bytes(), "srt");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1500);
        assert_eq!(cues[0].end_ms, 4000);
        assert_eq!(cues[0].text, "Hello world!\nSecond line");
        assert_eq!(cues[1].start_ms, 62_050);
    }

    #[test]
    fn parses_ass_and_strips_formatting_tags_and_commas_in_text() {
        let ass = "[Script Info]\nTitle: Test\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:02:05.50,0:02:08.00,Default,,0,0,0,,{\\an8\\i1}Привет,{\\i0}\\Nмир!\n";
        let cues = parse_subtitles(ass.as_bytes(), "ass");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 125_500);
        assert_eq!(cues[0].end_ms, 128_000);
        assert_eq!(cues[0].text, "Привет,\nмир!");
    }

    #[test]
    fn decodes_cp1251_and_utf16_subtitles() {
        let (cp1251_bytes, _, _) =
            encoding_rs::WINDOWS_1251.encode("1\n00:00:01,000 --> 00:00:02,000\nТестовая строка\n");
        let cues = parse_subtitles(&cp1251_bytes, "srt");
        assert_eq!(cues[0].text, "Тестовая строка");

        let mut utf16le = vec![0xFFu8, 0xFE];
        for u in "1\n00:00:01,000 --> 00:00:02,000\nПривет\n".encode_utf16() {
            utf16le.extend_from_slice(&u.to_le_bytes());
        }
        let cues_u16 = parse_subtitles(&utf16le, "srt");
        assert_eq!(cues_u16[0].text, "Привет");
    }

    #[test]
    fn matches_best_subtitle_by_stem_and_searches_case_insensitively() {
        let s1 = TorrentFileInfo {
            file_id: 1,
            relative_path: PathBuf::from("Subs/Movie.S01E02.en.srt"),
            size_bytes: 100,
            kind: FileKind::Subtitle,
        };
        let s2 = TorrentFileInfo {
            file_id: 2,
            relative_path: PathBuf::from("Subs/Movie.S01E01.ru.srt"),
            size_bytes: 100,
            kind: FileKind::Subtitle,
        };
        let matched = match_best_subtitle(Path::new("Video/Movie.S01E01.mkv"), &[&s1, &s2]);
        assert_eq!(matched, Some(2));

        let cues = vec![
            SubtitleCue {
                start_ms: 1000,
                end_ms: 2000,
                text: "Привет Мир".into(),
            },
            SubtitleCue {
                start_ms: 3000,
                end_ms: 4000,
                text: "Другой текст".into(),
            },
        ];
        let hits = search_cues(&cues, "мир");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].start_ms, 1000);
    }

    #[test]
    fn handles_utf8_bom_utf16be_and_sorts_cues() {
        let mut utf8_bom = vec![0xEFu8, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(
            b"2\n00:00:05.000 --> 00:00:06.000\n<font color=\"#fff\">Later</font>\n\n1\n00:00:01,000 --> 00:00:02,000\nEarlier\n",
        );
        let cues = parse_subtitles(&utf8_bom, ".SRT");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1000);
        assert_eq!(cues[0].text, "Earlier");
        assert_eq!(cues[1].start_ms, 5000);
        assert_eq!(cues[1].text, "Later");

        let mut utf16be = vec![0xFEu8, 0xFF];
        for u in "1\n00:00:01,000 --> 00:00:02,000\nЗдравствуй\n".encode_utf16() {
            utf16be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(parse_subtitles(&utf16be, "srt")[0].text, "Здравствуй");
    }

    #[test]
    fn parses_ass_custom_format_order_and_hard_spaces() {
        let ass = "[Events]\nFormat: Start, End, Text\nDialogue: 0:00:10.5,0:00:12.250,Hello\\hworld\\nnext\n";
        let cues = parse_subtitles(ass.as_bytes(), "ssa");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 10_500);
        assert_eq!(cues[0].end_ms, 12_250);
        assert_eq!(cues[0].text, "Hello world\nnext");
    }

    #[test]
    fn match_best_subtitle_returns_none_for_unrelated_or_empty() {
        let s1 = TorrentFileInfo {
            file_id: 7,
            relative_path: PathBuf::from("Other.srt"),
            size_bytes: 10,
            kind: FileKind::Subtitle,
        };
        assert_eq!(match_best_subtitle(Path::new("Movie.mkv"), &[]), None);
        assert_eq!(match_best_subtitle(Path::new("Movie.mkv"), &[&s1]), None);
    }

    #[test]
    fn ignores_empty_tag_cues_and_reversed_timestamps_and_handles_blank_query() {
        let srt = "1\n00:00:05,000 --> 00:00:02,000\nReversed\n\n2\n00:00:01,000 --> 00:00:02,000\n<i></i>\n\n3\n00:00:03,000 --> 00:00:04,000\n<i></i>\nKeep me\n";
        let cues = parse_subtitles(srt.as_bytes(), "srt");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Keep me");
        assert_eq!(search_cues(&cues, "   ").len(), 1);
    }

    #[test]
    fn cleans_ffmpeg_ass_rect_merges_segments_and_finds_active_cue() {
        let ass_rect = "12,0,Default,,0,0,0,,{\\i1}First\\NSecond\\hLine";
        assert_eq!(clean_ass_dialogue_text(ass_rect), "First\nSecond Line");
        assert_eq!(clean_ass_dialogue_text("{\\b1}Plain\\nText"), "Plain\nText");

        let merged = merge_subtitle_cues(vec![
            SubtitleCue {
                start_ms: 5_000,
                end_ms: 6_500,
                text: "Second".to_string(),
            },
            SubtitleCue {
                start_ms: 1_000,
                end_ms: 2_500,
                text: "First".to_string(),
            },
            SubtitleCue {
                start_ms: 1_010,
                end_ms: 2_505,
                text: "First".to_string(),
            },
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].text, "First");
        assert_eq!(merged[1].text, "Second");
        assert_eq!(active_cue_at(&merged, 1_500).map(|c| c.text.as_str()), Some("First"));
        assert!(active_cue_at(&merged, 3_000).is_none());
    }
}
