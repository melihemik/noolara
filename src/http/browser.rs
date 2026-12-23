//! Which browser a request comes from, and whether it's new enough (`allow_browser`).

use std::fmt;

/// The browsers that most people have, see [`Request::browser`](super::Request::browser).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    /// Also those that are built on it and don't say what else they are, such as Brave and
    /// Samsung Internet.
    Chrome,
    Edge,
    Firefox,
    Opera,
    Safari,
    InternetExplorer,
}

impl fmt::Display for Browser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Browser::Chrome => "Chrome",
            Browser::Edge => "Edge",
            Browser::Firefox => "Firefox",
            Browser::Opera => "Opera",
            Browser::Safari => "Safari",
            Browser::InternetExplorer => "Internet Explorer",
        })
    }
}

/// `120.into()` or `(17, 2).into()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
}

impl From<u32> for Version {
    fn from(major: u32) -> Self {
        Version { major, minor: 0 }
    }
}

impl From<(u32, u32)> for Version {
    fn from((major, minor): (u32, u32)) -> Self {
        Version { major, minor }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// What browsers call themselves. They all claim to be others as well, so the order matters.
const NAMES: &[(&str, Browser)] = &[
    ("Edg/", Browser::Edge),
    ("EdgA/", Browser::Edge),
    ("EdgiOS/", Browser::Edge),
    ("Edge/", Browser::Edge),
    ("OPR/", Browser::Opera),
    ("Opera/", Browser::Opera),
    ("Firefox/", Browser::Firefox),
    ("FxiOS/", Browser::Firefox),
    ("Chrome/", Browser::Chrome),
    ("CriOS/", Browser::Chrome),
    ("MSIE ", Browser::InternetExplorer),
];

/// The version that comes after a name.
fn version_of(user_agent: &str, name: &str) -> Option<Version> {
    let (_, rest) = user_agent.split_once(name)?;
    let mut numbers = rest.split(|c: char| !c.is_ascii_digit()).map(|number| number.parse().ok());
    Some(Version { major: numbers.next()??, minor: numbers.next().flatten().unwrap_or(0) })
}

/// The browser that has sent this header. Programs and what isn't known have none, and neither
/// have those that read the web for others, even if they are called like a browser.
pub(super) fn browser_of(user_agent: &str) -> Option<(Browser, Version)> {
    let lower = user_agent.to_ascii_lowercase();
    if ["bot", "crawl", "spider", "http:", "https:"].iter().any(|word| lower.contains(word)) {
        return None;
    }
    let named = NAMES.iter().find_map(|(name, browser)| Some((*browser, version_of(user_agent, name)?)));
    let made_of = |engine: &str, name: &str| version_of(user_agent, name).filter(|_| user_agent.contains(engine));
    named
        .or_else(|| Some((Browser::InternetExplorer, made_of("Trident/", "rv:")?)))
        .or_else(|| Some((Browser::Safari, made_of("Safari/", "Version/")?)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    Any,
    Since(Version),
    Never,
}

/// The browsers that an app is made for, see
/// [`Context::allow_browser`](crate::controller::Context::allow_browser).
///
/// ```
/// use noolara::http::{Browser, Browsers};
///
/// let browsers = Browsers::any().since(Browser::Safari, (16, 4)).since(Browser::Firefox, 121).without(Browser::InternetExplorer);
/// assert!(browsers.allow("Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0"));
/// assert!(!browsers.allow("Mozilla/5.0 (X11; Linux x86_64; rv:115.0) Gecko/20100101 Firefox/115.0"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Browsers {
    rules: [Rule; 6],
}

impl Browsers {
    /// All of them, to begin with.
    pub fn any() -> Self {
        Browsers { rules: [Rule::Any; 6] }
    }

    /// Those that know WebP images, web push, badges, import maps, nested CSS and `:has`
    /// (`versions: :modern`): Chrome 120, Firefox 121, Opera 106 and Safari 17.2, which are from
    /// the end of 2023, or newer ones.
    pub fn modern() -> Self {
        Browsers::any()
            .since(Browser::Chrome, 120)
            .since(Browser::Firefox, 121)
            .since(Browser::Opera, 106)
            .since(Browser::Safari, (17, 2))
            .without(Browser::InternetExplorer)
    }

    /// Not older than this: `120`, or `(17, 2)` for 17.2.
    pub fn since(mut self, browser: Browser, version: impl Into<Version>) -> Self {
        self.rules[browser as usize] = Rule::Since(version.into());
        self
    }

    /// Not this one, whatever its version is.
    pub fn without(mut self, browser: Browser) -> Self {
        self.rules[browser as usize] = Rule::Never;
        self
    }

    /// Whether these are for the one with this `User-Agent` header. Those that nobody knows may do
    /// everything. Without a rule for Edge, for example, the version of Chrome counts that it's
    /// built on.
    pub fn allow(&self, user_agent: &str) -> bool {
        let Some((browser, version)) = browser_of(user_agent) else { return true };
        let is_fine = |browser: Browser, version: Version| match self.rules[browser as usize] {
            Rule::Any => true,
            Rule::Since(first) => version >= first,
            Rule::Never => false,
        };
        let origin = version_of(user_agent, "Chrome/").filter(|_| self.rules[browser as usize] == Rule::Any);
        is_fine(browser, version) && origin.is_none_or(|version| is_fine(Browser::Chrome, version))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDGE: &str =
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/119.0.0.0 Safari/537.36 Edg/119.0.0.0";
    const OPERA: &str =
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36 OPR/106.0.0.0";
    const ANDROID: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36";
    const SAMSUNG: &str = "Mozilla/5.0 (Linux; Android 13; SAMSUNG SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) \
                           SamsungBrowser/23.0 Chrome/115.0.0.0 Mobile Safari/537.36";
    const WEB_VIEW: &str = "Mozilla/5.0 (Linux; Android 13; Pixel 7 Build/TQ1A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 \
                            Chrome/121.0.6167.101 Mobile Safari/537.36";
    const IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1";
    const CHROME_ON_IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/120.0.6099.119 Mobile/15E148 Safari/604.1";
    const MAC: &str =
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.6.1 Safari/605.1.15";
    const FIREFOX: &str = "Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:109.0) Gecko/20100101 Firefox/115.0";
    const EXPLORER_11: &str = "Mozilla/5.0 (Windows NT 10.0; WOW64; Trident/7.0; .NET4.0C; rv:11.0) like Gecko";
    const EXPLORER_9: &str = "Mozilla/5.0 (compatible; MSIE 9.0; Windows NT 6.1; Trident/5.0)";
    const OLD_EDGE: &str =
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/64.0.3282.140 Safari/537.36 Edge/18.17763";
    const GOOGLE: &str = "Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko; compatible; Googlebot/2.1; +http://www.google.com/bot.html) Chrome/99.0.4844.84 Safari/537.36";
    const IN_AN_APP: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 16_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148";

    #[test]
    fn who_they_are() {
        let known = |user_agent: &str| browser_of(user_agent).map(|(browser, version)| format!("{browser} {version}")).unwrap_or_default();
        for (user_agent, name) in [
            (EDGE, "Edge 119.0"),
            (OPERA, "Opera 106.0"),
            (ANDROID, "Chrome 120.0"),
            (SAMSUNG, "Chrome 115.0"),
            (WEB_VIEW, "Chrome 121.0"),
            (IPHONE, "Safari 17.2"),
            (CHROME_ON_IPHONE, "Chrome 120.0"),
            (MAC, "Safari 15.6"),
            (FIREFOX, "Firefox 115.0"),
            (EXPLORER_11, "Internet Explorer 11.0"),
            (EXPLORER_9, "Internet Explorer 9.0"),
            (OLD_EDGE, "Edge 18.17763"),
        ] {
            assert_eq!(known(user_agent), name, "{user_agent}");
        }
        for user_agent in [GOOGLE, IN_AN_APP, "curl/8.5.0", "", "Chrome/", "Firefox/new", "Version/17.0", "Chrome/99999999999999"] {
            assert_eq!(known(user_agent), "", "{user_agent}");
        }
    }

    #[test]
    fn who_may_come_in() {
        let modern = Browsers::modern();
        for user_agent in [OPERA, ANDROID, WEB_VIEW, IPHONE, CHROME_ON_IPHONE, GOOGLE, IN_AN_APP, "curl/8.5.0", ""] {
            assert!(modern.allow(user_agent), "{user_agent}");
        }
        for user_agent in [EDGE, SAMSUNG, MAC, FIREFOX, EXPLORER_11, EXPLORER_9, OLD_EDGE] {
            assert!(!modern.allow(user_agent), "{user_agent}");
            assert!(Browsers::any().allow(user_agent), "{user_agent}");
        }
        let own = Browsers::modern().since(Browser::Edge, 119).since(Browser::Safari, (15, 6)).without(Browser::Opera);
        assert!(own.allow(EDGE) && own.allow(MAC) && !own.allow(OPERA) && !own.allow(OLD_EDGE));
        assert!(!own.clone().since(Browser::Safari, (15, 10)).allow(MAC), "15.6 is older than 15.10");
        assert_eq!(own.since(Browser::Edge, 1).rules[Browser::Edge as usize], Rule::Since(1.into()), "the last one counts");
    }
}
