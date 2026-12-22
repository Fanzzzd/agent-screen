//! The versions a feed names, ordered as Sparkle compares them, and the
//! newest one it offers this Mac.

#[cfg(not(test))]
use crate::prelude::*;
use core::fmt;

use roxmltree::{Document, ExpandedName, Node};
use url::Url;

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
        .flat_map(|list| children(list, "item".into()))
        .filter_map(|item| offer_of(item, channel, macos))
        .filter(|v| channel == Channel::Nightly || v.build == Build::Release)
        .max()
}

/// What Sparkle also weighs before it offers an item. No feed of ours says
/// any of it, so an item that does is never the newest version here.
const SPARKLE_JUDGES: [&str; 6] = [
    "maximumSystemVersion",
    "minimumUpdateVersion",
    "minimumAutoupdateVersion",
    "hardwareRequirements",
    "phasedRolloutInterval",
    "informationalUpdate",
];

/// The version of one `<item>`, when Sparkle offers it to `channel` and
/// this Mac can download and run it. A staged update is cancelled for it,
/// so an item that leaves any doubt has none.
fn offer_of(item: Node<'_, '_>, channel: Channel, macos: (u32, u32, u32)) -> Option<Version> {
    if SPARKLE_JUDGES
        .iter()
        .any(|name| children(item, (SPARKLE, *name).into()).next().is_some())
    {
        return None;
    }
    let named = element(item, "channel")
        .ok()?
        .filter(|name| !name.is_empty());
    if named.is_some_and(|name| !channel.sparkle_channels().contains(&name.as_str())) {
        return None;
    }
    if let Some(minimum) = element(item, "minimumSystemVersion").ok()?
        && parse_macos(&minimum)? > macos
    {
        return None;
    }
    let enclosure = children(item, "enclosure".into()).next()?;
    let download = enclosure
        .attributes()
        .find(|a| a.namespace().is_none() && a.name() == "url")?
        .value();
    let for_macs = enclosure
        .attribute((SPARKLE, "os"))
        .is_none_or(|os| os == "macos");
    if !for_macs || enclosure.has_attribute((SPARKLE, "deltaFrom")) || !downloads(download) {
        return None;
    }
    let version = version_named(item, enclosure, "version").ok()??;
    // What users see, and what the app compares once it is downloaded.
    let shown = version_named(item, enclosure, "shortVersionString").ok()?;
    shown
        .is_none_or(|shown| shown == version)
        .then_some(version)
}

/// An item says something in two ways, or in one nobody can read.
struct Unclear;

/// The version an item gives as `name`, if it does. Sparkle reads it from
/// the enclosure's attribute, and from the element without one.
fn version_named(
    item: Node<'_, '_>,
    enclosure: Node<'_, '_>,
    name: &str,
) -> Result<Option<Version>, Unclear> {
    let read = |text: Option<&str>| {
        text.map(|text| Version::parse(text).ok_or(Unclear))
            .transpose()
    };
    let attribute = read(enclosure.attribute((SPARKLE, name)))?;
    let element = read(element(item, name)?.as_deref())?;
    if attribute.is_some() && element.is_some() && attribute != element {
        return Err(Unclear);
    }
    Ok(attribute.or(element))
}

/// The text of an item's `sparkle:` element `name`, if it has one. Of
/// several, Sparkle picks one by the user's language.
fn element(item: Node<'_, '_>, name: &str) -> Result<Option<String>, Unclear> {
    let mut nodes = item
        .children()
        .filter(|node| node.is_element() && node.tag_name() == (SPARKLE, name).into());
    let first = nodes.next();
    if nodes.next().is_some() {
        return Err(Unclear);
    }
    Ok(first.map(text))
}

fn children<'a, 'input: 'a>(
    parent: Node<'a, 'input>,
    name: ExpandedName<'a, 'a>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    parent
        .children()
        .filter(move |node| node.is_element() && node.tag_name() == name)
}

/// All the text in `node`, around any comment, as `NSXMLNode` gives it.
fn text(node: Node<'_, '_>) -> String {
    let text: String = node
        .descendants()
        .filter(Node::is_text)
        .filter_map(|node| node.text())
        .collect();
    text.trim().into()
}

/// Whether `link` names a file on a web server. `Url` alone reads past
/// spaces and missing slashes, which `NSURL` doesn't.
fn downloads(link: &str) -> bool {
    link.strip_prefix("https://")
        .or_else(|| link.strip_prefix("http://"))
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(host, file)| !host.is_empty() && !file.is_empty())
        && !link.contains(char::is_whitespace)
        && Url::parse(link).is_ok()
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

    /// `item`, with `extra` elements of its own.
    fn item_with(version: &str, extra: &str) -> String {
        item(version, "15.0").replace(
            "      <enclosure",
            &format!("      {extra}\n      <enclosure"),
        )
    }

    fn offer_of_both(newer: &str, channel: Channel) -> Option<Version> {
        let feed = feed(&[newer.to_string(), item("0.1.61", "15.0")]);
        newest_offer(&feed, channel, MACOS)
    }

    #[test]
    fn a_channel_takes_only_the_items_sparkle_offers_it() {
        let (old, new) = (Some(v("0.1.61")), Some(v("0.1.62")));
        for (channel, stable, nightly) in [
            ("", new, new),
            ("<sparkle:channel></sparkle:channel>", new, new),
            ("<sparkle:channel> </sparkle:channel>", new, new),
            ("<sparkle:channel>nightly</sparkle:channel>", old, new),
            ("<sparkle:channel> nightly </sparkle:channel>", old, new),
            ("<sparkle:channel>beta</sparkle:channel>", old, old),
            ("<sparkle:channel>Nightly</sparkle:channel>", old, old),
            (
                "<sparkle:channel><!-- a -->beta</sparkle:channel>",
                old,
                old,
            ),
            (
                "<sparkle:channel><![CDATA[beta]]></sparkle:channel>",
                old,
                old,
            ),
            (
                "<sparkle:channel>nightly</sparkle:channel><sparkle:channel/>",
                old,
                old,
            ),
        ] {
            let item = item_with("0.1.62", channel);
            assert_eq!(offer_of_both(&item, Channel::Stable), stable, "{channel}");
            assert_eq!(offer_of_both(&item, Channel::Nightly), nightly, "{channel}");
        }
    }

    #[test]
    fn an_item_whose_versions_disagree_offers_nothing() {
        let (old, new) = (Some(v("0.1.61")), Some(v("0.1.62")));
        let element = "<sparkle:shortVersionString>0.1.62</sparkle:shortVersionString>";
        let base = item("0.1.62", "15.0");
        assert!(base.contains(element));
        let short = |text: &str| {
            base.replace(
                element,
                &format!("<sparkle:shortVersionString>{text}</sparkle:shortVersionString>"),
            )
        };
        let attribute = |item: &str, name: &str, value: &str| {
            item.replace(
                "<enclosure",
                &format!("<enclosure sparkle:{name}=\"{value}\""),
            )
        };
        let without = base.replace(element, "");
        for (item, offer) in [
            (base.clone(), new),
            (without.clone(), new),
            (attribute(&without, "shortVersionString", "0.1.62"), new),
            (attribute(&base, "version", "0.1.62"), new),
            (
                attribute(
                    &base.replace("<sparkle:version>0.1.62</sparkle:version>", ""),
                    "version",
                    "0.1.62",
                ),
                new,
            ),
            (short("0.1.60"), old),
            (short("0.1.62-nightly.20261222.1"), old),
            (short("latest"), old),
            (short(""), old),
            (attribute(&without, "shortVersionString", "0.1.60"), old),
            (attribute(&base, "shortVersionString", "0.1.60"), old),
            (attribute(&base, "version", "0.1.63"), old),
            (attribute(&short("0.1.63"), "version", "0.1.63"), old),
        ] {
            assert_eq!(offer_of_both(&item, Channel::Stable), offer, "{item}");
        }
        // As `appcast.sh` writes a nightly.
        let nightly = item("0.1.62.nightly.20261222.2", "15.0").replace(
            "<sparkle:shortVersionString>0.1.62.nightly.",
            "<sparkle:shortVersionString>0.1.62-nightly.",
        );
        assert!(nightly.contains("0.1.62-nightly.20261222.2"));
        let offer = offer_of_both(&nightly, Channel::Nightly);
        assert_eq!(offer, Some(v("0.1.62-nightly.20261222.2")));
    }

    #[test]
    fn an_item_with_a_condition_only_sparkle_judges_offers_nothing() {
        let old = Some(v("0.1.61"));
        for condition in [
            "<sparkle:maximumSystemVersion>15.1</sparkle:maximumSystemVersion>",
            "<sparkle:minimumUpdateVersion>0.1.61</sparkle:minimumUpdateVersion>",
            "<sparkle:minimumAutoupdateVersion>0.1.61</sparkle:minimumAutoupdateVersion>",
            "<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>",
            "<sparkle:phasedRolloutInterval>86400</sparkle:phasedRolloutInterval>",
            "<sparkle:informationalUpdate/>",
        ] {
            let item = item_with("0.1.62", condition);
            assert_eq!(offer_of_both(&item, Channel::Stable), old, "{condition}");
        }
        let windows =
            item("0.1.62", "15.0").replace("<enclosure", "<enclosure sparkle:os=\"windows\"");
        assert_eq!(offer_of_both(&windows, Channel::Stable), old);
        let mac = item("0.1.62", "15.0").replace("<enclosure", "<enclosure sparkle:os=\"macos\"");
        assert_eq!(offer_of_both(&mac, Channel::Stable), Some(v("0.1.62")));
    }

    #[test]
    fn an_item_with_a_broken_download_link_offers_nothing() {
        let link = "https://example.com/0.1.62.dmg";
        let base = item("0.1.62", "15.0");
        assert!(base.contains(link));
        let offer = |url: &str| offer_of_both(&base.replace(link, url), Channel::Stable);
        for good in [
            "https://github.com/a/b/releases/download/v0.1.62/App.dmg",
            "http://127.0.0.1:8123/0.1.62.dmg",
            "http://[::1]:8123/0.1.62.dmg",
            "https://example.com/A%20b.dmg?x=1",
        ] {
            assert_eq!(offer(good), Some(v("0.1.62")), "{good}");
        }
        for bad in [
            "https://[broken/update.dmg",
            "https://[broken]/update.dmg",
            "https://broken]/update.dmg",
            "https://example.com:port/update.dmg",
            "https://example.com:99999/update.dmg",
            "https://exa&lt;mple.com/update.dmg",
            "https://ex%00ample.com/update.dmg",
            "https://:443/update.dmg",
            "https://user@/update.dmg",
            "https:///update.dmg",
            "https://1.2.3.256/update.dmg",
        ] {
            assert_eq!(offer(bad), Some(v("0.1.61")), "{bad}");
        }
    }
}
