use reqwest::Url;
use roxmltree::{Document, Node};

use crate::downloaders::manifest_runner::{ByteRangeSpec, SegmentSpec, TrackPlan};

const MAX_GENERATED_SEGMENTS: usize = 50_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedDash {
    SplitTracks {
        video: Box<TrackPlan>,
        audio: Option<Box<TrackPlan>>,
    },
    DirectSplit {
        video_url: String,
        audio_url: Option<String>,
    },
}

#[derive(Clone, Copy)]
enum TrackKind {
    Video,
    Audio,
}

struct RepCandidate<'a> {
    node: Node<'a, 'a>,
    aset_node: Node<'a, 'a>,
    base_url: Url,
    height: u64,
    bandwidth: u64,
    id: String,
    period_duration_secs: Option<f64>,
}

pub fn parse_dash_mpd(base_url: &str, xml_text: &str) -> Option<ResolvedDash> {
    let mpd_url = Url::parse(base_url).ok()?;
    let doc = Document::parse(xml_text).ok()?;
    let mpd = doc.root_element();
    if !mpd.has_tag_name("MPD") {
        return None;
    }

    // Reject live/dynamic manifests so ffmpeg handles live edge synchronization cleanly.
    if let Some(mpd_type) = mpd.attribute("type")
        && mpd_type.trim().eq_ignore_ascii_case("dynamic")
    {
        return None;
    }

    let mpd_duration = mpd
        .attribute("mediaPresentationDuration")
        .and_then(parse_iso8601_duration);
    let mpd_base = resolve_child_base_url(&mpd_url, mpd)?;

    let mut video_candidates: Vec<RepCandidate<'_>> = Vec::new();
    let mut audio_candidates: Vec<RepCandidate<'_>> = Vec::new();

    for period in mpd.children().filter(|n| n.has_tag_name("Period")) {
        let period_base = resolve_child_base_url(&mpd_base, period)?;
        let period_dur = period
            .attribute("duration")
            .and_then(parse_iso8601_duration)
            .or(mpd_duration);

        for aset in period
            .children()
            .filter(|n| n.has_tag_name("AdaptationSet"))
        {
            if has_content_protection(aset) {
                continue;
            }
            let aset_base = resolve_child_base_url(&period_base, aset)?;
            let aset_kind = classify_adaptation_set(aset);

            for rep in aset
                .children()
                .filter(|n| n.has_tag_name("Representation"))
            {
                if has_content_protection(rep) {
                    continue;
                }
                let kind = aset_kind.or_else(|| classify_representation(rep));
                let Some(kind) = kind else {
                    continue;
                };
                let rep_base = resolve_child_base_url(&aset_base, rep)?;
                let height = rep
                    .attribute("height")
                    .or_else(|| aset.attribute("height"))
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                let bandwidth = rep
                    .attribute("bandwidth")
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                let id = rep.attribute("id").unwrap_or("").to_owned();

                let cand = RepCandidate {
                    node: rep,
                    aset_node: aset,
                    base_url: rep_base,
                    height,
                    bandwidth,
                    id,
                    period_duration_secs: period_dur,
                };
                match kind {
                    TrackKind::Video => video_candidates.push(cand),
                    TrackKind::Audio => audio_candidates.push(cand),
                }
            }
        }
        // Handle first Period for VOD assets.
        if !video_candidates.is_empty() || !audio_candidates.is_empty() {
            break;
        }
    }

    video_candidates.sort_by_key(|c| std::cmp::Reverse((c.height, c.bandwidth)));
    audio_candidates.sort_by_key(|c| std::cmp::Reverse(c.bandwidth));

    let best_video = video_candidates.first()?;
    let best_audio = audio_candidates.first();

    match resolve_representation(best_video) {
        Some(RepPlan::Segments(video_plan)) => {
            let audio_plan = best_audio.and_then(|a| match resolve_representation(a) {
                Some(RepPlan::Segments(p)) => Some(p),
                _ => None,
            });
            Some(ResolvedDash::SplitTracks {
                video: Box::new(video_plan),
                audio: audio_plan.map(Box::new),
            })
        }
        Some(RepPlan::DirectUrl(video_url)) => {
            let audio_url = best_audio.and_then(|a| match resolve_representation(a) {
                Some(RepPlan::DirectUrl(u)) => Some(u),
                _ => None,
            });
            Some(ResolvedDash::DirectSplit {
                video_url,
                audio_url,
            })
        }
        None => None,
    }
}

enum RepPlan {
    Segments(TrackPlan),
    DirectUrl(String),
}

fn resolve_representation(cand: &RepCandidate<'_>) -> Option<RepPlan> {
    if let Some(plan) = resolve_segment_template(cand) {
        return Some(RepPlan::Segments(plan));
    }
    if let Some(plan) = resolve_segment_list(cand) {
        return Some(RepPlan::Segments(plan));
    }
    // SegmentBase or bare BaseURL Representation (common on Facebook / Instagram DASH).
    if matches!(cand.base_url.scheme(), "http" | "https") {
        let has_direct_base = cand
            .node
            .children()
            .any(|n| n.has_tag_name("BaseURL"))
            || cand
                .aset_node
                .children()
                .any(|n| n.has_tag_name("BaseURL"))
            || cand
                .node
                .children()
                .any(|n| n.has_tag_name("SegmentBase"));
        if has_direct_base {
            return Some(RepPlan::DirectUrl(cand.base_url.to_string()));
        }
    }
    None
}

fn resolve_segment_template(cand: &RepCandidate<'_>) -> Option<TrackPlan> {
    let aset_tpl = cand
        .aset_node
        .children()
        .find(|n| n.has_tag_name("SegmentTemplate"));
    let rep_tpl = cand
        .node
        .children()
        .find(|n| n.has_tag_name("SegmentTemplate"));
    if aset_tpl.is_none() && rep_tpl.is_none() {
        return None;
    }

    let attr = |name: &str| {
        rep_tpl
            .and_then(|n| n.attribute(name))
            .or_else(|| aset_tpl.and_then(|n| n.attribute(name)))
    };

    let media_tpl = attr("media")?;
    let init_tpl = attr("initialization");
    let timescale = attr("timescale")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(1);
    let start_number = attr("startNumber")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(1);

    let init_segment = init_tpl.and_then(|tpl| {
        let expanded = expand_dash_template(tpl, &cand.id, cand.bandwidth, None, None);
        let url = resolve_http_url(&cand.base_url, &expanded)?;
        Some(SegmentSpec {
            url,
            byte_range: None,
            encryption: None,
            sequence: 0,
        })
    });

    let timeline_node = rep_tpl
        .and_then(|n| n.children().find(|c| c.has_tag_name("SegmentTimeline")))
        .or_else(|| aset_tpl.and_then(|n| n.children().find(|c| c.has_tag_name("SegmentTimeline"))));

    let mut segments = Vec::new();
    if let Some(tl) = timeline_node {
        let mut current_time: u64 = 0;
        let mut number = start_number;
        let period_ticks = cand
            .period_duration_secs
            .map(|s| (s * timescale as f64).round() as u64);

        for s_node in tl.children().filter(|c| c.has_tag_name("S")) {
            if let Some(t) = s_node
                .attribute("t")
                .and_then(|v| v.trim().parse::<u64>().ok())
            {
                current_time = t;
            }
            let d = s_node
                .attribute("d")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|&v| v > 0)?;
            let r_raw = s_node
                .attribute("r")
                .and_then(|v| v.trim().parse::<i64>().ok())
                .unwrap_or(0);

            let repeat_count: u64 = if r_raw < 0 {
                let total_ticks = period_ticks?;
                let remaining = total_ticks.saturating_sub(current_time);
                let total_segs = remaining.div_ceil(d);
                total_segs.saturating_sub(1)
            } else {
                r_raw as u64
            };

            for _ in 0..=repeat_count {
                if segments.len() >= MAX_GENERATED_SEGMENTS {
                    return None;
                }
                let expanded = expand_dash_template(
                    media_tpl,
                    &cand.id,
                    cand.bandwidth,
                    Some(number),
                    Some(current_time),
                );
                let url = resolve_http_url(&cand.base_url, &expanded)?;
                segments.push(SegmentSpec {
                    url,
                    byte_range: None,
                    encryption: None,
                    sequence: number,
                });
                current_time = current_time.saturating_add(d);
                number = number.saturating_add(1);
            }
        }
    } else {
        let duration = attr("duration")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)?;
        let period_secs = cand.period_duration_secs?;
        let seg_secs = duration as f64 / timescale as f64;
        let count = ((period_secs / seg_secs).ceil() as usize).clamp(1, MAX_GENERATED_SEGMENTS);

        for i in 0..count {
            let number = start_number.saturating_add(i as u64);
            let time = (i as u64).saturating_mul(duration);
            let expanded = expand_dash_template(
                media_tpl,
                &cand.id,
                cand.bandwidth,
                Some(number),
                Some(time),
            );
            let url = resolve_http_url(&cand.base_url, &expanded)?;
            segments.push(SegmentSpec {
                url,
                byte_range: None,
                encryption: None,
                sequence: number,
            });
        }
    }

    if segments.is_empty() {
        return None;
    }

    Some(TrackPlan {
        init_segment,
        segments,
    })
}

fn resolve_segment_list(cand: &RepCandidate<'_>) -> Option<TrackPlan> {
    let aset_list = cand
        .aset_node
        .children()
        .find(|n| n.has_tag_name("SegmentList"));
    let rep_list = cand
        .node
        .children()
        .find(|n| n.has_tag_name("SegmentList"));
    let list_node = rep_list.or(aset_list)?;

    let init_node = rep_list
        .and_then(|n| n.children().find(|c| c.has_tag_name("Initialization")))
        .or_else(|| aset_list.and_then(|n| n.children().find(|c| c.has_tag_name("Initialization"))));

    let init_segment = init_node.and_then(|n| {
        let source = n.attribute("sourceURL")?;
        let url = resolve_http_url(&cand.base_url, source)?;
        let byte_range = n.attribute("range").and_then(parse_dash_range);
        Some(SegmentSpec {
            url,
            byte_range,
            encryption: None,
            sequence: 0,
        })
    });

    let mut segments = Vec::new();
    for (idx, seg_node) in list_node
        .children()
        .filter(|c| c.has_tag_name("SegmentURL"))
        .enumerate()
    {
        let raw_media = seg_node.attribute("media");
        let url = match raw_media {
            Some(m) => resolve_http_url(&cand.base_url, m)?,
            None => cand.base_url.to_string(),
        };
        let byte_range = seg_node.attribute("mediaRange").and_then(parse_dash_range);
        segments.push(SegmentSpec {
            url,
            byte_range,
            encryption: None,
            sequence: idx as u64,
        });
    }

    if segments.is_empty() {
        return None;
    }

    Some(TrackPlan {
        init_segment,
        segments,
    })
}

fn expand_dash_template(
    tpl: &str,
    rep_id: &str,
    bandwidth: u64,
    number: Option<u64>,
    time: Option<u64>,
) -> String {
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut rest = tpl;

    while let Some(idx) = rest.find('$') {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 1..];
        let Some(end_idx) = after.find('$') else {
            out.push('$');
            out.push_str(after);
            return out;
        };
        let token = &after[..end_idx];
        rest = &after[end_idx + 1..];

        if token.is_empty() {
            out.push('$');
        } else if token == "RepresentationID" {
            out.push_str(rep_id);
        } else if token == "Bandwidth" {
            out.push_str(&bandwidth.to_string());
        } else if let Some(val) = format_dash_numeric_token(token, "Number", number) {
            out.push_str(&val);
        } else if let Some(val) = format_dash_numeric_token(token, "Time", time) {
            out.push_str(&val);
        } else {
            out.push('$');
            out.push_str(token);
            out.push('$');
        }
    }

    out.push_str(rest);
    out
}

fn format_dash_numeric_token(token: &str, name: &str, value: Option<u64>) -> Option<String> {
    let val = value?;
    if token == name {
        return Some(val.to_string());
    }
    let fmt = token.strip_prefix(name)?;
    let spec = fmt.strip_prefix('%')?;
    let width_str = spec.strip_suffix('d')?;
    let zero_pad = width_str.starts_with('0');
    let width = width_str.parse::<usize>().ok()?;
    if zero_pad {
        Some(format!("{val:0width$}"))
    } else {
        Some(format!("{val:width$}"))
    }
}

/// Parses ISO 8601 duration strings like `PT1H2M3.5S` into seconds.
pub fn parse_iso8601_duration(raw: &str) -> Option<f64> {
    let s = raw.trim();
    let time_part = s.strip_prefix("PT")?;
    if time_part.is_empty() {
        return Some(0.0);
    }

    let mut total = 0.0;
    let mut num = String::new();
    for ch in time_part.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
        } else {
            let v: f64 = num.parse().ok()?;
            num.clear();
            match ch {
                'H' | 'h' => total += v * 3600.0,
                'M' | 'm' => total += v * 60.0,
                'S' | 's' => total += v,
                _ => return None,
            }
        }
    }
    if !num.is_empty() {
        return None;
    }
    Some(total)
}

fn parse_dash_range(raw: &str) -> Option<ByteRangeSpec> {
    let (start_s, end_s) = raw.trim().split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if end < start {
        return None;
    }
    Some(ByteRangeSpec {
        offset: start,
        length: end - start + 1,
    })
}

fn has_content_protection(node: Node<'_, '_>) -> bool {
    node.children().any(|c| c.has_tag_name("ContentProtection"))
}

fn classify_adaptation_set(node: Node<'_, '_>) -> Option<TrackKind> {
    if let Some(ct) = node.attribute("contentType") {
        let lower = ct.trim().to_ascii_lowercase();
        if lower == "video" {
            return Some(TrackKind::Video);
        }
        if lower == "audio" {
            return Some(TrackKind::Audio);
        }
    }
    classify_mime(node.attribute("mimeType")).or_else(|| {
        if node.attribute("height").is_some() || node.attribute("width").is_some() {
            Some(TrackKind::Video)
        } else {
            None
        }
    })
}

fn classify_representation(node: Node<'_, '_>) -> Option<TrackKind> {
    classify_mime(node.attribute("mimeType")).or_else(|| {
        if node.attribute("height").is_some() || node.attribute("width").is_some() {
            Some(TrackKind::Video)
        } else {
            None
        }
    })
}

fn classify_mime(mime: Option<&str>) -> Option<TrackKind> {
    let lower = mime?.trim().to_ascii_lowercase();
    if lower.starts_with("video/") {
        Some(TrackKind::Video)
    } else if lower.starts_with("audio/") {
        Some(TrackKind::Audio)
    } else {
        None
    }
}

fn resolve_child_base_url(parent: &Url, node: Node<'_, '_>) -> Option<Url> {
    let Some(base_node) = node.children().find(|n| n.has_tag_name("BaseURL")) else {
        return Some(parent.clone());
    };
    let text = base_node.text().map(str::trim).unwrap_or("");
    if text.is_empty() {
        return Some(parent.clone());
    }
    let joined = parent.join(text).ok()?;
    if matches!(joined.scheme(), "http" | "https") {
        Some(joined)
    } else {
        None
    }
}

fn resolve_http_url(base: &Url, raw: &str) -> Option<String> {
    let joined = base.join(raw.trim()).ok()?;
    if matches!(joined.scheme(), "http" | "https") {
        Some(joined.to_string())
    } else {
        None
    }
}
