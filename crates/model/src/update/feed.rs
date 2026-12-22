//! The versions a feed names, ordered as Sparkle compares them, and the
//! newest one it offers this Mac.

use core::fmt;

use super::Channel;

/// `Nightly` comes first: a nightly of `X.Y.Z` ranks below its release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Build {
    Nightly { date: u32, run: u64 },
    Release,
}

/// A release or Nightly build's version, ordered by rule 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub base: (u64, u64, u64),
    pub build: Build,
}

impl Version {
    /// `X.Y.Z`, or a nightly as users see it (`X.Y.Z-nightly.YYYYMMDD.N`)
    /// or as Sparkle does (`X.Y.Z.nightly.YYYYMMDD.N`). None for anything
    /// else.
    pub fn parse(text: &str) -> Option<Self> {
        let nightly = text
            .split_once("-nightly.")
            .or_else(|| text.split_once(".nightly."));
        let (base, build) = match nightly {
            None => (text, Build::Release),
            Some((base, build)) => {
                let (date, run) = build.split_once('.')?;
                let date = parse_date(date)?;
                let run = number(run).filter(|run| *run > 0)?;
                (base, Build::Nightly { date, run })
            }
        };
        let base = parse_base(base)?;
        Some(Self { base, build })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor, patch) = self.base;
        write!(f, "{major}.{minor}.{patch}")?;
        match self.build {
            Build::Nightly { date, run } => write!(f, "-nightly.{date:08}.{run}"),
            Build::Release => Ok(()),
        }
    }
}

/// `X.Y.Z`.
pub(super) fn parse_base(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.').map(number);
    let base = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(base)
}

/// `YYYYMMDD`.
pub(super) fn parse_date(text: &str) -> Option<u32> {
    if text.len() != 8 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let date: u32 = text.parse().ok()?;
    let (month, day) = (date / 100 % 100, date % 100);
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some(date)
}

/// Digits without a leading zero, as `SemVer` has them.
fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    (digits && (text == "0" || !text.starts_with('0')))
        .then(|| text.parse().ok())
        .flatten()
}

/// The newest version `channel` takes from its `feed`, for a Mac on
/// `macos`. None for a feed that is cut short, malformed or no feed at
/// all, and for one that offers nothing this Mac can install: the staged
/// update then stays.
///
/// Sparkle parses the feed itself before it installs anything. This reads
/// only the form `apps/macos/scripts/appcast.sh` writes.
pub fn newest_offer(feed: &str, channel: Channel, macos: (u32, u32, u32)) -> Option<Version> {
    if !feed.trim_end().ends_with("</rss>") || feed.contains("<!--") {
        return None;
    }
    let mut newest = None;
    let mut rest = feed;
    while let Some((_, after)) = rest.split_once("<item>") {
        let (item, next) = after.split_once("</item>")?;
        if item.contains("<item>") {
            return None;
        }
        let offer = offer_of(item, macos)
            .filter(|v| channel == Channel::Nightly || v.build == Build::Release);
        newest = newest.max(offer);
        rest = next;
    }
    newest
}

/// The version of one `<item>`, when this Mac can download and run it.
fn offer_of(item: &str, macos: (u32, u32, u32)) -> Option<Version> {
    let runs = !item.contains("<sparkle:minimumSystemVersion")
        || element(item, "sparkle:minimumSystemVersion")
            .and_then(parse_macos)
            .is_some_and(|minimum| minimum <= macos);
    if !runs || !item.contains("<enclosure ") {
        return None;
    }
    Version::parse(element(item, "sparkle:version")?)
}

fn element<'a>(item: &'a str, name: &str) -> Option<&'a str> {
    let (_, after) = item.split_once(&format!("<{name}>"))?;
    let (text, _) = after.split_once(&format!("</{name}>"))?;
    Some(text.trim())
}

/// `15`, `15.5` or `15.5.1`.
fn parse_macos(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split('.').map(|part| part.parse::<u32>().ok());
    let version = (
        parts.next()??,
        parts.next().unwrap_or(Some(0))?,
        parts.next().unwrap_or(Some(0))?,
    );
    parts.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{nightly_version, sparkle_version};

    const MACOS: (u32, u32, u32) = (15, 5, 0);

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn item(version: &str, minimum: &str) -> String {
        format!(
            r#"    <item>
      <title>Agent Screen {version}</title>
      <pubDate>Mon, 21 Dec 2026 15:01:13 +0000</pubDate>
      <sparkle:version>{version}</sparkle:version>
      <sparkle:shortVersionString>{version}</sparkle:shortVersionString>
      <sparkle:minimumSystemVersion>{minimum}</sparkle:minimumSystemVersion>
      <enclosure url="https://example.com/{version}.dmg" sparkle:edSignature="x==" length="3" type="application/octet-stream"/>
    </item>
"#
        )
    }

    fn feed(items: &[String]) -> String {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>Agent Screen</title>
{}  </channel>
</rss>
"#,
            items.concat()
        )
    }

    #[test]
    fn versions_read_both_spellings_of_a_nightly() {
        let nightly = Version {
            base: (0, 1, 62),
            build: Build::Nightly {
                date: 20_261_222,
                run: 226,
            },
        };
        assert_eq!(v("0.1.62-nightly.20261222.226"), nightly);
        assert_eq!(v("0.1.62.nightly.20261222.226"), nightly);
        assert_eq!(nightly.to_string(), "0.1.62-nightly.20261222.226");
        assert_eq!(v("0.1.61").to_string(), "0.1.61");
        for bad in [
            "",
            "1",
            "0.1",
            "v0.1.2",
            "0.1.02",
            "0.1.2.3",
            "0.1.2-rc1",
            "0.1.2 ",
            "+0.1.2",
            "0.1.2-nightly.20261222",
            "0.1.2-nightly.20261222.0",
            "0.1.2-nightly.20261322.1",
            "0.1.2-nightly.2026122.1",
            "0.1.2-nightly.20261222.1.1",
            "0.1.99999999999999999999999",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn versions_order_as_sparkle_compares() {
        // The order Sparkle 2.10.1 gave these (`check-sparkle-order.sh`).
        let nightly = |date, run| sparkle_version(&nightly_version("0.1.49", date, run).unwrap());
        let ordered = [
            "0.1.49".to_string(),
            nightly("20261204", 1),
            nightly("20261204", 2),
            nightly("20261204", 10),
            nightly("20261205", 11),
            "0.1.50".to_string(),
            "0.1.100".to_string(),
            "0.2.0".to_string(),
        ];
        for pair in ordered.windows(2) {
            assert!(v(&pair[0]) < v(&pair[1]), "{} < {}", pair[0], pair[1]);
        }
    }

    #[test]
    fn a_feed_offers_the_newest_version_of_its_channel() {
        let nightly = item("0.1.62.nightly.20261222.226", "15.0");
        let release = item("0.1.61", "15.0");
        for items in [
            [nightly.clone(), release.clone()],
            [release, nightly.clone()],
        ] {
            let feed = feed(&items);
            assert_eq!(
                newest_offer(&feed, Channel::Nightly, MACOS),
                Some(v("0.1.62-nightly.20261222.226"))
            );
            assert_eq!(
                newest_offer(&feed, Channel::Stable, MACOS),
                Some(v("0.1.61")),
                "Stable never takes a nightly"
            );
        }
        let promoted = feed(&[nightly, item("0.1.62", "15.0")]);
        assert_eq!(
            newest_offer(&promoted, Channel::Nightly, MACOS),
            Some(v("0.1.62"))
        );
    }

    #[test]
    fn a_feed_offers_nothing_this_macos_cannot_run() {
        let old = item("0.1.61", "15.0");
        let offer = |minimum| {
            let feed = feed(&[item("0.1.62", minimum), old.clone()]);
            newest_offer(&feed, Channel::Stable, MACOS)
        };
        for runs in ["15", "15.5", "15.5.0", "14.9.9"] {
            assert_eq!(offer(runs), Some(v("0.1.62")), "{runs}");
        }
        for not in ["15.5.1", "15.6", "26.0", "", "15.x", "15.0.0.0"] {
            assert_eq!(offer(not), Some(v("0.1.61")), "{not:?}");
        }
        let unbounded = feed(&[old]).replace(
            "<sparkle:minimumSystemVersion>15.0</sparkle:minimumSystemVersion>",
            "",
        );
        assert_eq!(
            newest_offer(&unbounded, Channel::Stable, MACOS),
            Some(v("0.1.61"))
        );
    }

    #[test]
    fn a_broken_feed_offers_nothing() {
        let good = feed(&[item("0.1.61", "15.0")]);
        let offer = |feed: &str| newest_offer(feed, Channel::Nightly, MACOS);
        assert_eq!(offer(&good), Some(v("0.1.61")));
        assert_eq!(offer(""), None);
        assert_eq!(
            offer("<!DOCTYPE html><html><body>Not Found</body></html>"),
            None
        );
        // Cut anywhere before the closing tag, as a dropped connection leaves it.
        let end = good.find("</rss>").unwrap();
        for cut in 0..end + "</rss>".len() - 1 {
            assert_eq!(offer(good.get(..cut).unwrap()), None, "cut at {cut}");
        }
        assert_eq!(offer(&good.replace("    </item>\n", "")), None);
        assert_eq!(offer(&good.replace("<item>", "<item><item>")), None);
        assert_eq!(offer(&good.replace("    <item>", "<!-- <item>")), None);
        assert_eq!(
            offer(&good.replace("<enclosure", "<link")),
            None,
            "nothing to download"
        );
        assert_eq!(offer(&feed(&[])), None);
        for unknown in ["0.2.0-beta.1", "2", "latest"] {
            assert_eq!(offer(&feed(&[item(unknown, "15.0")])), None, "{unknown}");
        }
    }
}
