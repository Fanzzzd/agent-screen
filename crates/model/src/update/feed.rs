//! The versions a feed names, ordered as Sparkle compares them, and the
//! newest one it offers this Mac.

use core::fmt;

use roxmltree::{Document, ExpandedName, Node};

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

const SPARKLE: &str = "http://www.andymatuschak.org/xml-namespaces/sparkle";

/// The newest version `channel` takes from its `feed`, for a Mac on
/// `macos`. None for a feed that isn't well-formed XML, and for one that
/// offers nothing this Mac can download and run: the staged update then
/// stays. Sparkle parses the feed itself before it installs anything.
pub fn newest_offer(feed: &str, channel: Channel, macos: (u32, u32, u32)) -> Option<Version> {
    let document = Document::parse(feed).ok()?;
    let rss = document.root_element();
    if rss.tag_name() != "rss".into() {
        return None;
    }
    children(rss, "channel".into())
        .flat_map(|channel| children(channel, "item".into()))
        .filter_map(|item| offer_of(item, macos))
        .filter(|v| channel == Channel::Nightly || v.build == Build::Release)
        .max()
}

/// The version of one `<item>`, when this Mac can download and run it.
fn offer_of(item: Node<'_, '_>, macos: (u32, u32, u32)) -> Option<Version> {
    let sparkle = |name| children(item, (SPARKLE, name).into()).next();
    let runs = sparkle("minimumSystemVersion").is_none_or(|minimum| {
        text(minimum)
            .and_then(parse_macos)
            .is_some_and(|m| m <= macos)
    });
    let download = children(item, "enclosure".into())
        .next()?
        .attributes()
        .find(|a| a.namespace().is_none() && a.name() == "url")?
        .value();
    if !runs || !downloads(download) {
        return None;
    }
    Version::parse(text(sparkle("version")?)?)
}

fn children<'a, 'input: 'a>(
    parent: Node<'a, 'input>,
    name: ExpandedName<'a, 'a>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    parent
        .children()
        .filter(move |node| node.is_element() && node.tag_name() == name)
}

fn text<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    node.text().map(str::trim)
}

/// Whether `url` names a file on a web server.
fn downloads(url: &str) -> bool {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(host, file)| !host.is_empty() && !file.is_empty())
        && !url.contains(char::is_whitespace)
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

    #[test]
    fn an_item_that_is_only_text_offers_nothing() {
        let old = item("0.1.61", "15.0");
        let fake = item("0.9.0", "15.0");
        for (open, close) in [("<![CDATA[", "]]>"), ("<!--", "-->")] {
            for hidden in [
                format!("{open}{fake}{close}"),
                format!("<description>{open}{fake}{close}</description>"),
            ] {
                let feed = feed(&[hidden, old.clone()]);
                assert_eq!(
                    newest_offer(&feed, Channel::Stable, MACOS),
                    Some(v("0.1.61")),
                    "{open}"
                );
            }
        }
        let notes = old.replace(
            "<title>",
            "<description><![CDATA[<item> <sparkle:version>0.9.0</sparkle:version>]]></description><title>",
        );
        assert_eq!(
            newest_offer(&feed(&[notes]), Channel::Stable, MACOS),
            Some(v("0.1.61"))
        );
    }

    #[test]
    fn a_feed_with_broken_nesting_offers_nothing() {
        let good = feed(&[item("0.1.61", "15.0")]);
        for (whole, broken) in [
            ("</sparkle:version>", "</version>"),
            ("</title>\n      <pubDate>", "<pubDate></title>"),
            ("<sparkle:version>", "<b><sparkle:version></b>"),
            ("</channel>", ""),
            ("</channel>\n</rss>", "</rss>\n</channel>"),
            ("</rss>", "</rss><rss></rss>"),
            ("<channel>", "<channel attribute>"),
            ("<rss version=\"2.0\"", "<rss version=2.0"),
            (" xmlns:sparkle=", " xmlns:other="),
        ] {
            let bad = good.replacen(whole, broken, 1);
            assert_ne!(bad, good, "{whole}");
            assert_eq!(newest_offer(&bad, Channel::Stable, MACOS), None, "{broken}");
        }
        let elsewhere = good
            .replace("<channel>", "<other>")
            .replace("</channel>", "</other>");
        assert_eq!(newest_offer(&elsewhere, Channel::Stable, MACOS), None);
    }

    #[test]
    fn a_version_without_a_download_is_no_offer() {
        let old = item("0.1.61", "15.0");
        let url = "url=\"https://example.com/0.9.0.dmg\"";
        for bad in [
            "",
            "url=\"\"",
            "url=\" \"",
            "url=\"0.9.0.dmg\"",
            "url=\"https://\"",
            "url=\"https:///0.9.0.dmg\"",
            "url=\"file:///tmp/0.9.0.dmg\"",
            "url=\"ftp://example.com/0.9.0.dmg\"",
            "url=\"https://exa mple.com/0.9.0.dmg\"",
            "sparkle:url=\"https://example.com/0.9.0.dmg\"",
        ] {
            let broken = item("0.9.0", "15.0").replace(url, bad);
            let feed = feed(&[broken, old.clone()]);
            assert_eq!(
                newest_offer(&feed, Channel::Stable, MACOS),
                Some(v("0.1.61")),
                "{bad}"
            );
        }
        let plain = item("0.9.0", "15.0").replace("https://", "http://");
        assert_eq!(
            newest_offer(&feed(&[plain]), Channel::Stable, MACOS),
            Some(v("0.9.0"))
        );
    }
}
