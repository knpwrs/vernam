//! Tracking parameters in pasted links (`utm_source`, `fbclid`, YouTube's
//! `si`), and the same links without them. Not Desktop's: Signal Desktop
//! sends links as pasted.
//!
//! The rules are ClearURLs' (<https://clearurls.xyz>), as the `clearurls`
//! crate embeds them, plus [`EXTRA`] for parameters ClearURLs doesn't list
//! yet.

use std::sync::OnceLock;

use clearurls::UrlCleaner;
use url::Url;

/// Parameters ClearURLs doesn't remove (yet), by site: the hosts, matched
/// with their subdomains, and the parameter names.
const EXTRA: &[(&[&str], &[&str])] = &[
    // YouTube's share sheet adds `is` (as well as `si`, which ClearURLs has).
    (&["youtube.com", "youtu.be"], &["is"]),
];

/// A pasted link with tracking, and the link without it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracked {
    pub link: String,
    pub clean: String,
}

/// Links checked in one paste, so a huge paste doesn't hold up typing.
const MAX_LINKS: usize = 50;

/// Built once: compiling ClearURLs' rules takes about 25 ms. [`warm`]
/// builds them off the main thread before the first paste.
fn cleaner() -> Option<&'static UrlCleaner> {
    static CLEANER: OnceLock<Option<UrlCleaner>> = OnceLock::new();
    CLEANER
        .get_or_init(|| {
            UrlCleaner::from_embedded_rules()
                .inspect_err(|e| tracing::warn!("couldn't load the tracking parameter rules: {e}"))
                .ok()
        })
        .as_ref()
}

/// Compiles the rules on a background thread.
pub fn warm() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("tracking-rules".into()).spawn(|| {
            cleaner();
        });
    });
}

/// The links in `text` that carry tracking parameters, each once, in the
/// order they first appear (of the first [`MAX_LINKS`]).
pub fn tracked_links(text: &str) -> Vec<Tracked> {
    let mut seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    for link in find_links(text).take(MAX_LINKS) {
        let link = link.as_str();
        if !seen.insert(link) {
            continue;
        }
        if let Some(clean) = clean_link(link) {
            found.push(Tracked { link: link.to_owned(), clean });
        }
    }
    found
}

/// Links as [`tracked_links`] finds them.
pub fn find_links(text: &str) -> impl Iterator<Item = linkify::Link<'_>> {
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url]);
    finder.links(text).collect::<Vec<_>>().into_iter()
}

/// `link` without its tracking, or `None` when it has none.
pub fn clean_link(link: &str) -> Option<String> {
    let http = |u: &Url| matches!(u.scheme(), "http" | "https");
    let parsed = Url::parse(link).ok().filter(http)?;
    // What ClearURLs is given: no fragment (it rewrites one as if it were a
    // query, so `#/route` would come back as `#%2Froute`), and no empty
    // pairs (its parser stops at the first, dropping every parameter after
    // it).
    let mut probe = parsed.clone();
    probe.set_fragment(None);
    let pairs: Vec<(String, String)> = parsed.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    if pairs.is_empty() {
        probe.set_query(None);
    } else {
        probe.query_pairs_mut().clear().extend_pairs(&pairs);
    }
    let mut cleaned = cleaner()?.clear_single_url(&probe).ok()?.into_owned();
    remove_extra(&mut cleaned);
    let same_place = cleaned.scheme() == parsed.scheme()
        && cleaned.host_str() == parsed.host_str()
        && cleaned.port() == parsed.port()
        && cleaned.path() == parsed.path();
    if !same_place {
        // A redirect, now the address it leads to, or a rule that edits the
        // path (Amazon's `/ref=`).
        if !http(&cleaned) {
            return None;
        }
        // ClearURLs decodes a redirect's target until it stops changing
        // and puts `http://` before one without a scheme; take only a
        // target that is one of the link's parameters as given. A path edit
        // stays on the host and adds no parameters.
        let given_target = pairs.iter().any(|(_, v)| Url::parse(v).is_ok_and(|target| target == cleaned));
        let path_edit = cleaned.host_str() == parsed.host_str()
            && cleaned.query_pairs().all(|(k, v)| pairs.iter().any(|(pk, pv)| *pk == k && *pv == v));
        if path_edit && !given_target {
            cleaned.set_fragment(parsed.fragment());
        } else if !given_target {
            return None;
        }
        let clean = cleaned.to_string();
        return (clean != link).then_some(clean);
    }
    // Only parameters went: take them out of the link as written, so the
    // rest (its percent-encoding, a domain in its own script, the
    // fragment) stays as pasted rather than as the URL parser writes it.
    let kept: std::collections::HashSet<String> = cleaned.query_pairs().map(|(k, _)| k.into_owned()).collect();
    let removed: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).filter(|k| !kept.contains(*k)).collect();
    if removed.is_empty() {
        return None;
    }
    Some(remove_params(link, &removed))
}

/// Applies [`EXTRA`] to `url`.
fn remove_extra(url: &mut Url) {
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else { return };
    let on = |site: &str| host == site || host.strip_suffix(site).is_some_and(|sub| sub.ends_with('.'));
    let Some((_, params)) = EXTRA.iter().find(|(sites, _)| sites.iter().any(|s| on(s))) else { return };
    if !url.query_pairs().any(|(k, _)| params.contains(&k.as_ref())) {
        return;
    }
    let kept: Vec<(String, String)> =
        url.query_pairs().filter(|(k, _)| !params.contains(&k.as_ref())).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept);
    }
}

/// `link` without the query parameters named `removed` (or empty ones),
/// the rest written as in `link`.
fn remove_params(link: &str, removed: &[&str]) -> String {
    let (before_fragment, fragment) = match link.find('#') {
        Some(at) => link.split_at(at),
        None => (link, ""),
    };
    let Some((base, query)) = before_fragment.split_once('?') else { return link.to_owned() };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or_default();
            let key = url::form_urlencoded::parse(key.as_bytes()).next().map(|(k, _)| k.into_owned()).unwrap_or_default();
            !pair.is_empty() && !removed.contains(&key.as_str())
        })
        .collect();
    if kept.is_empty() { format!("{base}{fragment}") } else { format!("{base}?{}{fragment}", kept.join("&")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_share_parameters_go() {
        assert_eq!(
            clean_link("https://www.youtube.com/live/Zbyu9eYSESA?is=-0iogsUyyFA-jtsq").as_deref(),
            Some("https://www.youtube.com/live/Zbyu9eYSESA")
        );
        assert_eq!(
            clean_link("https://youtu.be/dQw4w9WgXcQ?si=abc123&t=42").as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ?t=42"),
            "the time stays"
        );
        assert_eq!(
            clean_link("https://m.youtube.com/watch?v=dQw4w9WgXcQ&is=x&si=y").as_deref(),
            Some("https://m.youtube.com/watch?v=dQw4w9WgXcQ")
        );
        // `is` is only YouTube's.
        assert_eq!(clean_link("https://example.com/search?is=open"), None);
    }

    #[test]
    fn global_rules_apply_everywhere() {
        assert_eq!(
            clean_link("https://example.com/a?id=7&utm_source=news&utm_medium=email&fbclid=xyz").as_deref(),
            Some("https://example.com/a?id=7")
        );
    }

    #[test]
    fn a_clean_link_is_left_alone() {
        // The URL parser would add a slash; nothing comes off, so no offer.
        assert_eq!(clean_link("https://example.com"), None);
        assert_eq!(clean_link("https://signal.org/blog/?page=2#top"), None);
        assert_eq!(clean_link("mailto:someone@example.com"), None);
    }

    #[test]
    fn the_rest_of_the_link_stays_as_written() {
        assert_eq!(
            clean_link("https://bücher.de/suche?q=caf%C3%A9+au+lait&utm_source=x#Ergebnisse").as_deref(),
            Some("https://bücher.de/suche?q=caf%C3%A9+au+lait#Ergebnisse")
        );
    }

    #[test]
    fn fragments_and_empty_pairs_are_not_mistaken_for_tracking() {
        // ClearURLs alone would rewrite these fragments, or drop `id` and `b`.
        assert_eq!(clean_link("https://app.example.com/#/dashboard"), None);
        assert_eq!(clean_link("https://en.wikipedia.org/wiki/Rust#:~:text=some%20words"), None);
        assert_eq!(clean_link("https://example.com/?&id=7"), None);
        assert_eq!(clean_link("https://example.com/?a=1&&b=2"), None);
        assert_eq!(
            clean_link("https://example.com/a?utm_source=x#/route/x").as_deref(),
            Some("https://example.com/a#/route/x")
        );
        assert_eq!(
            clean_link("https://example.com/?a=1&&b=2&utm_source=x").as_deref(),
            Some("https://example.com/?a=1&b=2")
        );
    }

    #[test]
    fn a_redirect_becomes_where_it_goes() {
        assert_eq!(
            clean_link("https://www.youtube.com/redirect?event=video_description&q=https%3A%2F%2Fexample.com%2Fpage").as_deref(),
            Some("https://example.com/page")
        );
    }

    #[test]
    fn a_redirect_is_taken_only_as_given() {
        // Decoded twice, `%2526` would split the search in two.
        assert_eq!(clean_link("https://www.google.com/url?q=https%3A%2F%2Fshop.example%2F%3Fq%3Dsalt%2526pepper"), None);
        // Nor to the same host.
        assert_eq!(clean_link("https://www.google.com/url?q=https://www.google.com/search%3Fq%3Dsalt%2526pepper"), None);
        // No scheme: ClearURLs would make it plain http.
        assert_eq!(clean_link("https://www.google.com/url?q=www.example.com%2Fx"), None);
    }

    #[test]
    fn links_are_found_in_text_once_each() {
        let text = "watch https://youtu.be/abc?si=1 and https://youtu.be/abc?si=1, then https://signal.org.";
        assert_eq!(
            tracked_links(text),
            vec![Tracked { link: "https://youtu.be/abc?si=1".into(), clean: "https://youtu.be/abc".into() }]
        );
    }
}
