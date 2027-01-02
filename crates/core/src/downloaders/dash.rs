use reqwest::Url;
use roxmltree::{Document, Node};

use crate::downloaders::manifest_runner::{ByteRangeSpec, SegmentSpec, TrackPlan};

const MAX_GENERATED_SEGMENTS: usize = 50_000;
const PREVIEW_MAX_SEGMENTS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedDashPreview {
    Segments(TrackPlan),
    DirectVideoUrl(String),
}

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
            let audio_plan = if let Some(a) = best_audio {
                // Never silently drop an advertised audio track (would produce a mute video).
                match resolve_representation(a) {
                    Some(RepPlan::Segments(p)) => Some(p),
                    _ => return None,
                }
            } else {
                None
            };
            Some(ResolvedDash::SplitTracks {
                video: Box::new(video_plan),
                audio: audio_plan.map(Box::new),
            })
        }
        Some(RepPlan::DirectUrl(video_url)) => {
            let audio_url = if let Some(a) = best_audio {
                match resolve_representation(a) {
                    Some(RepPlan::DirectUrl(u)) => Some(u),
                    _ => return None,
                }
            } else {
                None
            };
            Some(ResolvedDash::DirectSplit {
                video_url,
                audio_url,
            })
        }
        None => None,
    }
}

pub fn parse_dash_mpd_for_preview(base_url: &str, xml_text: &str) -> Option<ResolvedDashPreview> {
    let mpd_url = Url::parse(base_url).ok()?;
    let doc = Document::parse(xml_text).ok()?;
    let mpd = doc.root_element();
    if !mpd.has_tag_name("MPD") {
        return None;
    }

    let mpd_duration = mpd
        .attribute("mediaPresentationDuration")
        .and_then(parse_iso8601_duration);
    let mpd_base = resolve_child_base_url(&mpd_url, mpd)?;

    let mut video_candidates: Vec<RepCandidate<'_>> = Vec::new();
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
                if !matches!(kind, Some(TrackKind::Video)) {
                    continue;
                }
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

                video_candidates.push(RepCandidate {
                    node: rep,
                    aset_node: aset,
                    base_url: rep_base,
                    height,
                    bandwidth,
                    id,
                    period_duration_secs: period_dur,
                });
            }
        }
        if !video_candidates.is_empty() {
            break;
        }
    }

    if video_candidates.is_empty() {
        return None;
    }

    video_candidates.sort_by_key(|c| {
        let nz_bw = if c.bandwidth == 0 {
            u64::MAX
        } else {
            c.bandwidth
        };
        if c.height >= 360 {
            (0u8, c.height, nz_bw)
        } else {
            (1u8, u64::MAX - c.height, nz_bw)
        }
    });

    for cand in &video_candidates {
        match resolve_representation_with_limit(cand, Some(PREVIEW_MAX_SEGMENTS)) {
            Some(RepPlan::Segments(plan)) => return Some(ResolvedDashPreview::Segments(plan)),
            Some(RepPlan::DirectUrl(url)) => return Some(ResolvedDashPreview::DirectVideoUrl(url)),
            None => {}
        }
    }
    None
}

enum RepPlan {
    Segments(TrackPlan),
    DirectUrl(String),
}

fn resolve_representation(cand: &RepCandidate<'_>) -> Option<RepPlan> {
    resolve_representation_with_limit(cand, None)
}

fn resolve_representation_with_limit(
    cand: &RepCandidate<'_>,
    max_segments: Option<usize>,
) -> Option<RepPlan> {
    if let Some(plan) = resolve_segment_template(cand, max_segments) {
        return Some(RepPlan::Segments(plan));
    }
    if let Some(plan) = resolve_segment_list(cand, max_segments) {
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

fn resolve_segment_template(
    cand: &RepCandidate<'_>,
    max_segments: Option<usize>,
) -> Option<TrackPlan> {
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
                if let Some(limit) = max_segments {
                    let remaining_slots = limit.saturating_sub(segments.len());
                    if remaining_slots == 0 {
                        break;
                    }
                    let max_r = remaining_slots.saturating_sub(1) as u64;
                    if let Some(total_ticks) = period_ticks {
                        let remaining = total_ticks.saturating_sub(current_time);
                        if remaining == 0 {
                            continue;
                        }
                        remaining.div_ceil(d).saturating_sub(1).min(max_r)
                    } else {
                        max_r
                    }
                } else {
                    let total_ticks = period_ticks?;
                    let remaining = total_ticks.saturating_sub(current_time);
                    if remaining == 0 {
                        continue;
                    }
                    let total_segs = remaining.div_ceil(d);
                    total_segs.saturating_sub(1)
                }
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
                if max_segments.is_some_and(|limit| segments.len() >= limit) {
                    break;
                }
            }
            if max_segments.is_some_and(|limit| segments.len() >= limit) {
                break;
            }
        }
    } else {
        let duration = attr("duration")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)?;
        let count = if let Some(limit) = max_segments {
            if let Some(period_secs) = cand.period_duration_secs {
                let seg_secs = duration as f64 / timescale as f64;
                ((period_secs / seg_secs).ceil() as usize).clamp(1, limit)
            } else {
                limit
            }
        } else {
            let period_secs = cand.period_duration_secs?;
            let seg_secs = duration as f64 / timescale as f64;
            ((period_secs / seg_secs).ceil() as usize).clamp(1, MAX_GENERATED_SEGMENTS)
        };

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

fn resolve_segment_list(
    cand: &RepCandidate<'_>,
    max_segments: Option<usize>,
) -> Option<TrackPlan> {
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
        let byte_range = n.attribute("range").and_then(parse_dash_range);
        let url = match n.attribute("sourceURL") {
            Some(source) => resolve_http_url(&cand.base_url, source)?,
            None if byte_range.is_some() => cand.base_url.to_string(),
            None => return None,
        };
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
        if max_segments.is_some_and(|limit| segments.len() >= limit) {
            break;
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

/// Parses ISO 8601 duration strings (`P[nY][nM][nD][T[nH][nM][nS]]`) into seconds.
pub fn parse_iso8601_duration(raw: &str) -> Option<f64> {
    let s = raw.trim();
    let rest = s.strip_prefix('P')?;
    if rest.is_empty() {
        return None;
    }

    let (date_part, time_part) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };
    if date_part.is_empty() && time_part.is_some_and(str::is_empty) {
        return None;
    }

    let mut total = 0.0;
    if !date_part.is_empty() {
        let mut num = String::new();
        for ch in date_part.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                num.push(ch);
            } else {
                let v: f64 = num.parse().ok()?;
                num.clear();
                match ch {
                    'Y' | 'y' => total += v * 365.0 * 86_400.0,
                    'M' | 'm' => total += v * 30.0 * 86_400.0,
                    'D' | 'd' => total += v * 86_400.0,
                    _ => return None,
                }
            }
        }
        if !num.is_empty() {
            return None;
        }
    }

    if let Some(tp) = time_part {
        let mut num = String::new();
        for ch in tp.chars() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_iso8601_duration_supports_full_date_and_time() {
        assert_eq!(parse_iso8601_duration("PT45.2S"), Some(45.2));
        assert_eq!(parse_iso8601_duration("P0DT15S"), Some(15.0));
        assert_eq!(parse_iso8601_duration("P0Y0M0DT0H1M30.5S"), Some(90.5));
        assert_eq!(parse_iso8601_duration("P1DT2H"), Some(86_400.0 + 7200.0));
        assert!(parse_iso8601_duration("P").is_none());
        assert!(parse_iso8601_duration("PT").is_none());
        assert!(parse_iso8601_duration("PT10").is_none());
        assert!(parse_iso8601_duration("10S").is_none());
    }

    #[test]
    fn segment_list_init_inherits_base_url_when_source_url_omitted() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT4S">
          <Period>
            <AdaptationSet contentType="video" mimeType="video/mp4">
              <Representation id="v1" bandwidth="1000000" height="720">
                <BaseURL>https://cdn.example/video.mp4</BaseURL>
                <SegmentList>
                  <Initialization range="0-100"/>
                  <SegmentURL mediaRange="101-500"/>
                </SegmentList>
              </Representation>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        let ResolvedDash::SplitTracks { video, audio } =
            parse_dash_mpd("https://cdn.example/m.mpd", mpd).expect("resolved")
        else {
            panic!("expected SplitTracks");
        };
        assert!(audio.is_none());
        let init = video.init_segment.expect("init segment");
        assert_eq!(init.url, "https://cdn.example/video.mp4");
        assert_eq!(
            init.byte_range,
            Some(ByteRangeSpec {
                offset: 0,
                length: 101
            })
        );
    }

    #[test]
    fn segment_timeline_r_minus_one_at_period_end_does_not_add_extra_segment() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT4S">
          <Period>
            <AdaptationSet contentType="video" mimeType="video/mp4">
              <Representation id="v1" bandwidth="1000000">
                <SegmentTemplate timescale="1000" media="seg_$Number$.m4s" startNumber="1">
                  <SegmentTimeline>
                    <S t="0" d="4000"/>
                    <S t="4000" d="2000" r="-1"/>
                  </SegmentTimeline>
                </SegmentTemplate>
              </Representation>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        let ResolvedDash::SplitTracks { video, .. } =
            parse_dash_mpd("https://cdn.example/m.mpd", mpd).expect("resolved")
        else {
            panic!("expected SplitTracks");
        };
        assert_eq!(video.segments.len(), 1);
    }

    #[test]
    fn dash_returns_none_instead_of_silently_dropping_audio() {
        // Video uses SegmentTemplate, audio uses BaseURL (mismatched plan types -> fallback to ffmpeg).
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT4S">
          <Period>
            <AdaptationSet contentType="video" mimeType="video/mp4">
              <Representation id="v1" bandwidth="1000000" height="720">
                <SegmentTemplate timescale="1" duration="2" media="v_$Number$.m4s"/>
              </Representation>
            </AdaptationSet>
            <AdaptationSet contentType="audio" mimeType="audio/mp4">
              <Representation id="a1" bandwidth="128000">
                <BaseURL>https://cdn.example/audio.m4a</BaseURL>
              </Representation>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        assert!(parse_dash_mpd("https://cdn.example/m.mpd", mpd).is_none());
    }

    #[test]
    fn parse_dash_mpd_for_preview_supports_dynamic_picks_lowest_360p_and_caps_segments() {
        let mpd = r#"<MPD type="dynamic">
          <Period>
            <AdaptationSet contentType="audio" mimeType="audio/mp4">
              <Representation id="a1" bandwidth="128000">
                <SegmentTemplate timescale="1" duration="2" media="a_$Number$.m4s" initialization="a_init.mp4"/>
              </Representation>
            </AdaptationSet>
            <AdaptationSet contentType="video" mimeType="video/mp4">
              <Representation id="v1080" bandwidth="5000000" height="1080">
                <SegmentTemplate timescale="1" duration="2" media="v1080_$Number$.m4s" initialization="v1080_init.mp4"/>
              </Representation>
              <Representation id="v360_hi" bandwidth="1200000" height="360">
                <SegmentTemplate timescale="1" duration="2" media="v360_hi_$Number$.m4s" initialization="v360_hi_init.mp4"/>
              </Representation>
              <Representation id="v360_lo" bandwidth="700000" height="360">
                <SegmentTemplate timescale="1" duration="2" media="v360_lo_$Number$.m4s" initialization="v360_lo_init.mp4"/>
              </Representation>
              <Representation id="v144" bandwidth="200000" height="144">
                <SegmentTemplate timescale="1" duration="2" media="v144_$Number$.m4s" initialization="v144_init.mp4"/>
              </Representation>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        let ResolvedDashPreview::Segments(plan) =
            parse_dash_mpd_for_preview("https://cdn.example/live.mpd", mpd).expect("preview plan")
        else {
            panic!("expected Segments");
        };
        assert_eq!(
            plan.init_segment.as_ref().map(|s| s.url.as_str()),
            Some("https://cdn.example/v360_lo_init.mp4")
        );
        assert_eq!(plan.segments.len(), PREVIEW_MAX_SEGMENTS);
        assert_eq!(plan.segments[0].url, "https://cdn.example/v360_lo_1.m4s");

        let direct_mpd = r#"<MPD type="static">
          <Period>
            <AdaptationSet contentType="video" mimeType="video/mp4">
              <Representation id="hd" bandwidth="2000000" height="720">
                <BaseURL>https://cdn.example/hd.mp4</BaseURL>
              </Representation>
              <Representation id="sd" bandwidth="600000" height="360">
                <BaseURL>https://cdn.example/sd.mp4</BaseURL>
              </Representation>
            </AdaptationSet>
          </Period>
        </MPD>"#;
        assert_eq!(
            parse_dash_mpd_for_preview("https://cdn.example/direct.mpd", direct_mpd),
            Some(ResolvedDashPreview::DirectVideoUrl(
                "https://cdn.example/sd.mp4".to_owned()
            ))
        );
    }
}
