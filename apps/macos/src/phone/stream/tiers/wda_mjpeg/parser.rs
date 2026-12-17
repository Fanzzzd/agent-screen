//! Stateful multipart MJPEG parser that parses `Content-Length` once per part
//! and fills recycled `Vec<u8>` buffers directly without re-scanning headers or
//! `memmove`-draining partial JPEG payloads on every socket chunk.

use super::{LatestJpeg, MJPEG_MAX_FRAME_BYTES};
use crate::phone::stream::WARN;

const HEADER_CAPACITY: usize = 4096;
/// Without `Content-Length`, an unterminated scan keeps only this much tail.
const SCAN_KEEP_BYTES: usize = 4096;
const SCAN_TRIM_AFTER: usize = 16 * 1024;

enum ParseState {
    Header(Vec<u8>),
    Body { buf: Vec<u8>, target: usize },
}

/// What one header in the buffer led to.
enum PartStep {
    /// Consumed a part or a header; keep scanning.
    Continue,
    /// `on_frame` asked to stop.
    Stop,
    /// The body continues past the buffer: fill `buf` up to `target` bytes.
    Body { buf: Vec<u8>, target: usize },
}

pub(super) struct MjpegStreamParser {
    state: ParseState,
    warned_no_content_length: bool,
}

fn is_jpeg(body: &[u8]) -> bool {
    body.len() >= 4 && body[0] == 0xFF && body[1] == 0xD8
}

fn warn_parse(msg: impl FnOnce() -> String) {
    WARN.warn_steady("mjpeg-parse", msg);
}

/// `Content-Length` of a part's headers, or `None` for the outer multipart
/// response or when the header is missing or out of bounds.
fn part_content_length(headers: &str) -> Option<usize> {
    let header = |name: &str| {
        headers.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    };
    let is_multipart_outer = headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("content-type")
                && v.to_ascii_lowercase().contains("multipart/")
        })
    });
    if is_multipart_outer {
        return None;
    }
    let raw = header("content-length")?;
    match raw.parse::<usize>() {
        Ok(cl) if cl > 0 && cl <= MJPEG_MAX_FRAME_BYTES => Some(cl),
        Ok(cl) => {
            warn_parse(|| {
                format!(
                    "phone stream: MJPEG part Content-Length out of bounds ({cl}); falling back to SOI/EOI scan"
                )
            });
            None
        }
        Err(err) => {
            warn_parse(|| {
                format!(
                    "phone stream: invalid MJPEG Content-Length '{raw}' ({err}); falling back to SOI/EOI scan"
                )
            });
            None
        }
    }
}

/// Consume the header ending at `sep` (and its body, if already buffered).
fn take_part(
    hdr: &mut Vec<u8>,
    sep: usize,
    latest: &LatestJpeg,
    on_frame: &mut impl FnMut(Vec<u8>) -> bool,
) -> PartStep {
    let content_len = part_content_length(&String::from_utf8_lossy(&hdr[..sep]));
    let body_start = sep + 4;
    let Some(cl) = content_len else {
        hdr.drain(..body_start);
        return PartStep::Continue;
    };
    if hdr.len() - body_start < cl {
        let mut buf = latest.take_buf(cl);
        buf.extend_from_slice(&hdr[body_start..]);
        return PartStep::Body { buf, target: cl };
    }
    let body = &hdr[body_start..body_start + cl];
    if !is_jpeg(body) {
        warn_parse(|| {
            format!(
                "phone stream: inline MJPEG part ({cl} bytes) missing JPEG SOI header; discarding"
            )
        });
        hdr.drain(..body_start + cl);
        return PartStep::Continue;
    }
    let mut frame = latest.take_buf(cl);
    frame.extend_from_slice(body);
    hdr.drain(..body_start + cl);
    if on_frame(frame) {
        PartStep::Continue
    } else {
        PartStep::Stop
    }
}

impl MjpegStreamParser {
    pub(super) fn new() -> Self {
        Self {
            state: ParseState::Header(Vec::with_capacity(HEADER_CAPACITY)),
            warned_no_content_length: false,
        }
    }

    pub(super) fn reset(&mut self, latest: &LatestJpeg) {
        let old = std::mem::replace(
            &mut self.state,
            ParseState::Header(Vec::with_capacity(HEADER_CAPACITY)),
        );
        self.warned_no_content_length = false;
        if let ParseState::Body { buf, .. } = old {
            latest.recycle_buf(buf);
        }
    }

    /// Feed incoming socket bytes, calling `on_frame` for each completed JPEG.
    /// Returns `false` if `on_frame` asked to stop.
    pub(super) fn feed(
        &mut self,
        mut input: &[u8],
        latest: &LatestJpeg,
        mut on_frame: impl FnMut(Vec<u8>) -> bool,
    ) -> bool {
        while !input.is_empty() {
            let keep_going = match &mut self.state {
                ParseState::Body { .. } => match self.fill_body(input, latest, &mut on_frame) {
                    Some(rest) => {
                        input = rest;
                        true
                    }
                    None => false,
                },
                ParseState::Header(hdr) => {
                    hdr.extend_from_slice(input);
                    input = &[];
                    self.scan_header(latest, &mut on_frame)
                }
            };
            if !keep_going {
                return false;
            }
        }
        true
    }

    /// Append to the pending body; hand it to `on_frame` once complete.
    /// Returns the unconsumed input, or `None` if `on_frame` asked to stop.
    fn fill_body<'a>(
        &mut self,
        input: &'a [u8],
        latest: &LatestJpeg,
        on_frame: &mut impl FnMut(Vec<u8>) -> bool,
    ) -> Option<&'a [u8]> {
        let ParseState::Body { buf, target } = &mut self.state else {
            return Some(input);
        };
        let take = target.saturating_sub(buf.len()).min(input.len());
        buf.extend_from_slice(&input[..take]);
        let rest = &input[take..];
        if buf.len() < *target {
            return Some(rest);
        }
        let completed = std::mem::take(buf);
        self.state = ParseState::Header(Vec::with_capacity(HEADER_CAPACITY));
        if is_jpeg(&completed) {
            return on_frame(completed).then_some(rest);
        }
        warn_parse(|| {
            format!(
                "phone stream: MJPEG part body ({} bytes) missing JPEG SOI header; discarding",
                completed.len()
            )
        });
        latest.recycle_buf(completed);
        Some(rest)
    }

    /// Emit every complete part in the header buffer. Returns `false` if
    /// `on_frame` asked to stop.
    fn scan_header(
        &mut self,
        latest: &LatestJpeg,
        on_frame: &mut impl FnMut(Vec<u8>) -> bool,
    ) -> bool {
        if let ParseState::Header(hdr) = &mut self.state
            && hdr.len() > MJPEG_MAX_FRAME_BYTES
        {
            let len = hdr.len();
            warn_parse(|| {
                format!(
                    "phone stream: MJPEG header buffer exceeded {MJPEG_MAX_FRAME_BYTES} bytes ({len}); clearing buffer"
                )
            });
            hdr.clear();
            return true;
        }
        loop {
            let ParseState::Header(hdr) = &mut self.state else {
                return true;
            };
            let header_sep = hdr.windows(4).position(|w| w == b"\r\n\r\n");
            let soi = hdr.windows(2).position(|w| w == [0xFF, 0xD8]);
            if let Some(sep) = header_sep
                && soi.is_none_or(|s| sep < s)
            {
                match take_part(hdr, sep, latest, on_frame) {
                    PartStep::Continue => continue,
                    PartStep::Stop => return false,
                    PartStep::Body { buf, target } => {
                        self.state = ParseState::Body { buf, target };
                        return true;
                    }
                }
            }
            let Some(frame) = self.scan_soi_eoi(soi, latest) else {
                return true;
            };
            if !on_frame(frame) {
                return false;
            }
        }
    }

    /// Fallback when a server omits `Content-Length`: cut the next `FF D8`
    /// .. `FF D9` span out of the header buffer, if complete.
    fn scan_soi_eoi(&mut self, soi: Option<usize>, latest: &LatestJpeg) -> Option<Vec<u8>> {
        let ParseState::Header(hdr) = &mut self.state else {
            return None;
        };
        let Some(s) = soi else {
            if hdr.len() > SCAN_TRIM_AFTER {
                let keep = hdr.len().saturating_sub(SCAN_KEEP_BYTES);
                hdr.drain(..keep);
            }
            return None;
        };
        if s > 0 {
            hdr.drain(..s);
        }
        let eoi_rel = hdr[2..].windows(2).position(|w| w == [0xFF, 0xD9])?;
        if !self.warned_no_content_length {
            self.warned_no_content_length = true;
            tracing::warn!(
                "phone stream: MJPEG server omitted Content-Length; using SOI/EOI marker scan fallback"
            );
        }
        let end = 2 + eoi_rel + 2;
        let mut frame = latest.take_buf(end);
        frame.extend_from_slice(&hdr[..end]);
        hdr.drain(..end);
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mjpeg_stream_parser_parses_content_length_and_fallback_soi_eoi() {
        let slot = LatestJpeg::new();
        let mut parser = MjpegStreamParser::new();
        let mut frames = Vec::new();

        let jpg_exif = b"\xFF\xD8\xFF\xE1\x00\x0A\xFF\xD8EXIF\xFF\xD9BODY\xFF\xD9".to_vec();
        let stream_bytes = format!(
            "HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=--B\r\n\r\n\
             --B\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
            jpg_exif.len()
        );
        let mut wire = stream_bytes.into_bytes();
        wire.extend_from_slice(&jpg_exif);
        wire.extend_from_slice(b"\r\n--B\r\nContent-Type: image/jpeg\r\n\r\n\xFF\xD8NO_CL\xFF\xD9");

        for chunk in wire.chunks(7) {
            assert!(parser.feed(chunk, &slot, |f| {
                frames.push(f);
                true
            }));
        }
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], jpg_exif);
        assert_eq!(frames[1], b"\xFF\xD8NO_CL\xFF\xD9");
    }

    #[test]
    fn mjpeg_stream_parser_handles_whole_parts_in_one_chunk_and_stops_on_request() {
        let slot = LatestJpeg::new();
        let mut parser = MjpegStreamParser::new();
        let part = |body: &[u8]| {
            let mut p = format!("--B\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
            p.extend_from_slice(body);
            p.extend_from_slice(b"\r\n");
            p
        };
        let mut wire = part(b"\xFF\xD8one\xFF\xD9");
        wire.extend(part(b"\xFF\xD8two\xFF\xD9"));
        let mut frames = Vec::new();
        assert!(!parser.feed(&wire, &slot, |f| {
            frames.push(f);
            false
        }));
        assert_eq!(frames, vec![b"\xFF\xD8one\xFF\xD9".to_vec()]);
    }
}
