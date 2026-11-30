//! Lightweight RFC 5545 iCalendar parser and RFC 5546 iTIP `METHOD:REPLY` builder.

use wireshock_types::{Address, CalendarAttendee, CalendarInvite, RsvpStatus};

/// Unfold RFC 5545 continuation lines (CRLF or LF followed by a single space or tab).
fn unfold(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for part in raw.replace("\r\n", "\n").split('\n') {
        if let Some(rest) = part.strip_prefix(' ').or_else(|| part.strip_prefix('\t')) {
            if let Some(last) = lines.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        lines.push(part.to_string());
    }
    lines
}

/// Unescape RFC 5545 TEXT property escapes (`\,`, `\;`, `\n`, `\N`, `\\`).
fn unescape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

type ContentLine = (String, Vec<(String, String)>, String);

/// Split an iCalendar content line into `(PROPERTY_NAME_UPPER, params, value)`,
/// respecting quoted parameter values containing `:` or `;`.
fn split_line(line: &str) -> Option<ContentLine> {
    let mut in_quotes = false;
    let mut colon_pos = None;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon_pos = Some(i);
                break;
            }
            _ => {}
        }
    }
    let idx = colon_pos?;
    let head = &line[..idx];
    let val = line[idx + 1..].to_string();

    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    in_quotes = false;
    for ch in head.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            ';' if !in_quotes => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    parts.push(cur);

    let name = parts.first()?.trim().to_ascii_uppercase();
    if name.is_empty() {
        return None;
    }
    let mut params = Vec::new();
    for p in parts.into_iter().skip(1) {
        if let Some((k, v)) = p.split_once('=') {
            let key = k.trim().to_ascii_uppercase();
            let val = v.trim().trim_matches('"').to_string();
            params.push((key, val));
        }
    }
    Some((name, params, val))
}

fn param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn parse_mailto(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("mailto:") {
        trimmed[7..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse `YYYYMMDD` or `YYYYMMDDTHHMMSSZ` into Unix milliseconds.
/// Returns `(Option<unix_ms>, all_day)`.
fn parse_ical_dt(val: &str, params: &[(String, String)]) -> (Option<i64>, bool) {
    let v = val.trim();
    let is_date = param(params, "VALUE").is_some_and(|x| x.eq_ignore_ascii_case("DATE"))
        || (v.len() == 8 && v.bytes().all(|b| b.is_ascii_digit()));
    if v.len() < 8 {
        return (None, is_date);
    }
    let Ok(y) = v[0..4].parse::<i64>() else { return (None, is_date) };
    let Ok(m) = v[4..6].parse::<i64>() else { return (None, is_date) };
    let Ok(d) = v[6..8].parse::<i64>() else { return (None, is_date) };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return (None, is_date);
    }
    if is_date {
        let secs = days_from_civil(y, m, d) * 86_400;
        return (Some(secs * 1000), true);
    }
    if v.len() >= 16 && v.as_bytes()[8] == b'T' && v.ends_with('Z') {
        let Ok(hh) = v[9..11].parse::<i64>() else { return (None, false) };
        let Ok(mm) = v[11..13].parse::<i64>() else { return (None, false) };
        let Ok(ss) = v[13..15].parse::<i64>() else { return (None, false) };
        let secs = days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss;
        return (Some(secs * 1000), false);
    }
    // Floating or named-TZID timestamp: leave start_ms None so UI renders raw + TZID cleanly.
    (None, false)
}

fn format_utc_stamp(now_ms: i64) -> String {
    let secs = now_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T{hh:02}{mm:02}{ss:02}Z")
}

fn extract_meeting_url(haystack: &str) -> Option<String> {
    for token in haystack.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '(' | ')')) {
        let t = token.trim_end_matches(['.', ',', ';', ')']);
        if !(t.starts_with("https://") || t.starts_with("http://")) {
            continue;
        }
        let lower = t.to_ascii_lowercase();
        if lower.contains("meet.google.com/")
            || lower.contains("zoom.us/j/")
            || lower.contains("zoom.us/my/")
            || lower.contains("teams.microsoft.com/l/meetup-join")
            || lower.contains("teams.live.com/meet/")
            || lower.contains("webex.com/")
            || lower.contains("whereby.com/")
        {
            return Some(t.to_string());
        }
    }
    None
}

fn parse_partstat(s: Option<&str>) -> RsvpStatus {
    match s.map(|v| v.to_ascii_uppercase()).as_deref() {
        Some("ACCEPTED") => RsvpStatus::Accepted,
        Some("TENTATIVE") => RsvpStatus::Tentative,
        Some("DECLINED") => RsvpStatus::Declined,
        _ => RsvpStatus::NeedsAction,
    }
}

/// Parse an iCalendar (`.ics`) payload into a [`CalendarInvite`] summary.
pub fn parse_invite(raw: &str, part_id: &str) -> Option<CalendarInvite> {
    let lines = unfold(raw);
    let mut method = String::from("REQUEST");
    let mut in_event = false;
    let mut event_done = false;
    let mut sub_depth = 0usize;

    let mut uid = String::new();
    let mut summary = String::new();
    let mut start_ms = None;
    let mut end_ms = None;
    let mut all_day = false;
    let mut start_raw = None;
    let mut end_raw = None;
    let mut timezone = None;
    let mut location = None;
    let mut meeting_url = None;
    let mut organizer = None;
    let mut attendees: Vec<CalendarAttendee> = Vec::new();
    let mut sequence = 0u32;
    let mut cancelled = false;

    for line in &lines {
        let Some((name, params, val)) = split_line(line) else { continue };
        match name.as_str() {
            "METHOD" if !in_event => {
                method = val.trim().to_ascii_uppercase();
                if method == "CANCEL" {
                    cancelled = true;
                }
            }
            "BEGIN" => {
                let comp = val.trim().to_ascii_uppercase();
                if comp == "VEVENT" && !in_event && !event_done {
                    in_event = true;
                } else if in_event {
                    sub_depth += 1;
                }
            }
            "END" => {
                let comp = val.trim().to_ascii_uppercase();
                if in_event && sub_depth > 0 {
                    sub_depth -= 1;
                } else if in_event && comp == "VEVENT" {
                    in_event = false;
                    event_done = true;
                }
            }
            _ if in_event && sub_depth == 0 => match name.as_str() {
                "UID" => uid = val.trim().to_string(),
                "SUMMARY" => summary = unescape_text(val.trim()),
                "DTSTART" => {
                    let (ms, ad) = parse_ical_dt(&val, &params);
                    start_ms = ms;
                    all_day = ad;
                    start_raw = Some(val.trim().to_string());
                    if let Some(tz) = param(&params, "TZID") {
                        timezone = Some(tz.to_string());
                    }
                }
                "DTEND" => {
                    let (ms, _) = parse_ical_dt(&val, &params);
                    end_ms = ms;
                    end_raw = Some(val.trim().to_string());
                    if timezone.is_none() {
                        if let Some(tz) = param(&params, "TZID") {
                            timezone = Some(tz.to_string());
                        }
                    }
                }
                "LOCATION" => {
                    let loc = unescape_text(val.trim());
                    if !loc.is_empty() {
                        if meeting_url.is_none() {
                            meeting_url = extract_meeting_url(&loc);
                        }
                        location = Some(loc);
                    }
                }
                "DESCRIPTION" => {
                    if meeting_url.is_none() {
                        let desc = unescape_text(&val);
                        meeting_url = extract_meeting_url(&desc);
                    }
                }
                "X-GOOGLE-CONFERENCE" | "CONFERENCE" => {
                    let u = val.trim();
                    if u.starts_with("https://") || u.starts_with("http://") {
                        meeting_url = Some(u.to_string());
                    }
                }
                "ORGANIZER" => {
                    let email = parse_mailto(&val);
                    if !email.is_empty() {
                        let cn = param(&params, "CN").map(unescape_text).filter(|s| !s.is_empty());
                        organizer = Some(Address { name: cn, email });
                    }
                }
                "ATTENDEE" => {
                    let email = parse_mailto(&val);
                    if !email.is_empty() {
                        let cn = param(&params, "CN").map(unescape_text).filter(|s| !s.is_empty());
                        let status = parse_partstat(param(&params, "PARTSTAT"));
                        attendees.push(CalendarAttendee { email, name: cn, status });
                    }
                }
                "SEQUENCE" => {
                    sequence = val.trim().parse().unwrap_or(0);
                }
                "STATUS" if val.trim().eq_ignore_ascii_case("CANCELLED") => {
                    cancelled = true;
                }
                _ => {}
            },
            _ => {}
        }
    }

    if !event_done || (uid.is_empty() && summary.is_empty()) {
        return None;
    }
    if summary.is_empty() {
        summary = "(No title)".to_string();
    }
    Some(CalendarInvite {
        part_id: part_id.to_string(),
        method,
        uid,
        summary,
        start_ms,
        end_ms,
        all_day,
        start_raw,
        end_raw,
        timezone,
        location,
        meeting_url,
        organizer,
        attendees,
        sequence,
        cancelled,
    })
}

/// Output of [`build_reply_ics`]: the RFC 5546 `METHOD:REPLY` iCalendar text
/// plus metadata needed to construct the RFC 6047 RSVP email.
#[derive(Debug, Clone)]
pub struct BuiltCalendarReply {
    pub ics: String,
    pub organizer: Address,
    pub summary: String,
    pub subject: String,
    pub plain_body: String,
}

fn partstat_str(status: RsvpStatus) -> &'static str {
    match status {
        RsvpStatus::Accepted => "ACCEPTED",
        RsvpStatus::Tentative => "TENTATIVE",
        RsvpStatus::Declined => "DECLINED",
        RsvpStatus::NeedsAction => "NEEDS-ACTION",
    }
}

fn status_verb(status: RsvpStatus) -> (&'static str, &'static str) {
    match status {
        RsvpStatus::Accepted => ("Accepted", "accepted"),
        RsvpStatus::Tentative => ("Tentative", "tentatively accepted"),
        RsvpStatus::Declined => ("Declined", "declined"),
        RsvpStatus::NeedsAction => ("Updated", "updated"),
    }
}

/// Build an RFC 5546 iTIP `METHOD:REPLY` VCALENDAR payload for responding to
/// an invitation `.ics`.
pub fn build_reply_ics(
    raw_ics: &str,
    responder: &Address,
    status: RsvpStatus,
    now_ms: i64,
    fallback_organizer: Option<&Address>,
) -> Result<BuiltCalendarReply, String> {
    if status == RsvpStatus::NeedsAction {
        return Err("Choose Accept, Maybe, or Decline".into());
    }
    let lines = unfold(raw_ics);
    let mut in_event = false;
    let mut event_done = false;
    let mut sub_depth = 0usize;
    let mut in_vtz = false;
    let mut vtz_blocks: Vec<String> = Vec::new();

    let mut uid_line: Option<String> = None;
    let mut dtstart_line: Option<String> = None;
    let mut dtend_line: Option<String> = None;
    let mut recurrence_line: Option<String> = None;
    let mut sequence_line: Option<String> = None;
    let mut summary_line: Option<String> = None;
    let mut organizer_line: Option<String> = None;
    let mut summary_text = String::new();
    let mut organizer_addr: Option<Address> = None;

    for line in &lines {
        let Some((name, params, val)) = split_line(line) else { continue };
        if name == "BEGIN" && val.trim().eq_ignore_ascii_case("VTIMEZONE") && !in_event {
            in_vtz = true;
            vtz_blocks.push(line.clone());
            continue;
        }
        if in_vtz {
            vtz_blocks.push(line.clone());
            if name == "END" && val.trim().eq_ignore_ascii_case("VTIMEZONE") {
                in_vtz = false;
            }
            continue;
        }
        match name.as_str() {
            "BEGIN" => {
                let comp = val.trim().to_ascii_uppercase();
                if comp == "VEVENT" && !in_event && !event_done {
                    in_event = true;
                } else if in_event {
                    sub_depth += 1;
                }
            }
            "END" => {
                let comp = val.trim().to_ascii_uppercase();
                if in_event && sub_depth > 0 {
                    sub_depth -= 1;
                } else if in_event && comp == "VEVENT" {
                    in_event = false;
                    event_done = true;
                }
            }
            _ if in_event && sub_depth == 0 => match name.as_str() {
                "UID" => uid_line = Some(line.clone()),
                "DTSTART" => dtstart_line = Some(line.clone()),
                "DTEND" => dtend_line = Some(line.clone()),
                "RECURRENCE-ID" => recurrence_line = Some(line.clone()),
                "SEQUENCE" => sequence_line = Some(line.clone()),
                "SUMMARY" => {
                    summary_line = Some(line.clone());
                    summary_text = unescape_text(val.trim());
                }
                "ORGANIZER" => {
                    organizer_line = Some(line.clone());
                    let email = parse_mailto(&val);
                    if !email.is_empty() {
                        let cn = param(&params, "CN").map(unescape_text).filter(|s| !s.is_empty());
                        organizer_addr = Some(Address { name: cn, email });
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    let uid = uid_line.ok_or_else(|| "Calendar invitation is missing UID".to_string())?;
    let organizer = organizer_addr
        .or_else(|| fallback_organizer.cloned())
        .filter(|a| !a.email.trim().is_empty())
        .ok_or_else(|| "Calendar invitation has no organizer address".to_string())?;

    let mut out: Vec<String> = vec![
        "BEGIN:VCALENDAR".into(),
        "PRODID:-//WireShock//Calendar//EN".into(),
        "VERSION:2.0".into(),
        "METHOD:REPLY".into(),
    ];
    out.extend(vtz_blocks);
    out.push("BEGIN:VEVENT".into());
    out.push(uid);
    out.push(format!("DTSTAMP:{}", format_utc_stamp(now_ms)));
    if let Some(l) = dtstart_line {
        out.push(l);
    }
    if let Some(l) = dtend_line {
        out.push(l);
    }
    if let Some(l) = recurrence_line {
        out.push(l);
    }
    out.push(sequence_line.unwrap_or_else(|| "SEQUENCE:0".into()));
    if let Some(l) = summary_line {
        out.push(l);
    }
    if let Some(l) = organizer_line {
        out.push(l);
    } else {
        out.push(format!("ORGANIZER:mailto:{}", organizer.email));
    }
    let cn_param = responder
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| format!(";CN=\"{}\"", n.replace(['"', '\r', '\n'], "")))
        .unwrap_or_default();
    out.push(format!(
        "ATTENDEE;PARTSTAT={}{cn_param}:mailto:{}",
        partstat_str(status),
        responder.email.trim()
    ));
    out.push("END:VEVENT".into());
    out.push("END:VCALENDAR".into());

    let ics = format!("{}\r\n", out.join("\r\n"));
    let summary = if summary_text.is_empty() {
        "Calendar invitation".to_string()
    } else {
        summary_text
    };
    let (prefix, verb) = status_verb(status);
    let subject = format!("{prefix}: {summary}");
    let who = responder
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(&responder.email);
    let plain_body = format!("{who} has {verb} the invitation: {summary}\n");

    Ok(BuiltCalendarReply {
        ics,
        organizer,
        summary,
        subject,
        plain_body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_ICS: &str = "\
BEGIN:VCALENDAR\r\n\
PRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
VERSION:2.0\r\n\
METHOD:REQUEST\r\n\
BEGIN:VEVENT\r\n\
DTSTART:20261117T170000Z\r\n\
DTEND:20261117T180000Z\r\n\
UID:abc123@google.com\r\n\
ORGANIZER;CN=\"Ashish Ghimire\":mailto:ashish@echo.win\r\n\
ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;\r\n \
RSVP=TRUE;CN=Kaushal Subedi:mailto:kaushal@echo.win\r\n\
ATTENDEE;PARTSTAT=ACCEPTED;CN=Ashish Ghimire:mailto:ashish@echo.win\r\n\
LOCATION:https://meet.google.com/cnp-oiqn-oer\r\n\
SEQUENCE:1\r\n\
SUMMARY:Weekly Sync\\, Q4 Planning\r\n\
BEGIN:VALARM\r\n\
ACTION:DISPLAY\r\n\
SUMMARY:Alarm should not override event summary\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn parses_google_calendar_invite_and_unfolds_attendees() {
        let inv = parse_invite(SAMPLE_ICS, "2").expect("invite");
        assert_eq!(inv.part_id, "2");
        assert_eq!(inv.method, "REQUEST");
        assert_eq!(inv.uid, "abc123@google.com");
        assert_eq!(inv.summary, "Weekly Sync, Q4 Planning");
        assert!(!inv.all_day);
        assert!(inv.start_ms.is_some());
        assert_eq!(inv.end_ms.unwrap() - inv.start_ms.unwrap(), 3_600_000);
        assert_eq!(inv.meeting_url.as_deref(), Some("https://meet.google.com/cnp-oiqn-oer"));
        assert_eq!(inv.organizer.as_ref().unwrap().email, "ashish@echo.win");
        assert_eq!(inv.organizer.as_ref().unwrap().name.as_deref(), Some("Ashish Ghimire"));
        assert_eq!(inv.attendees.len(), 2);
        assert_eq!(inv.attendees[0].email, "kaushal@echo.win");
        assert_eq!(inv.attendees[0].status, RsvpStatus::NeedsAction);
        assert_eq!(inv.attendees[1].status, RsvpStatus::Accepted);
        assert_eq!(inv.sequence, 1);
        assert!(!inv.cancelled);
    }

    #[test]
    fn builds_valid_rfc5546_reply() {
        let me = Address {
            name: Some("Kaushal Subedi".into()),
            email: "kaushal@echo.win".into(),
        };
        let reply = build_reply_ics(SAMPLE_ICS, &me, RsvpStatus::Accepted, 1_763_398_800_000, None).unwrap();
        assert_eq!(reply.organizer.email, "ashish@echo.win");
        assert_eq!(reply.subject, "Accepted: Weekly Sync, Q4 Planning");
        assert!(reply.ics.contains("METHOD:REPLY\r\n"));
        assert!(reply.ics.contains("UID:abc123@google.com\r\n"));
        assert!(reply.ics.contains("ATTENDEE;PARTSTAT=ACCEPTED;CN=\"Kaushal Subedi\":mailto:kaushal@echo.win\r\n"));
        assert!(reply.ics.contains("SEQUENCE:1\r\n"));
    }
}
