//! GitHub's autolink extension: bare `www.` hosts, `http://`, `https://`,
//! and `ftp://` URLs, and email addresses in text become links.
//!
//! The rules follow the GFM specification's extended autolinks: a link
//! starts a line or follows whitespace or one of `*`, `_`, `~`, and `(`; its
//! domain is dot-separated segments of letters, digits, `_`, and `-`, with
//! no `_` in its last two; and trailing punctuation, an unbalanced `)`, and
//! a trailing entity reference stay out of it.

use alloc::vec::Vec;
use core::ops::Range;

/// What kind of link a bare autolink is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bare {
    /// A URL with its scheme, which is its own destination.
    Url,
    /// A `www.` host, whose destination takes `http://`.
    Www,
    /// An email address, whose destination takes `mailto:`.
    Email,
}

/// The schemes an extended URL autolink may have.
const SCHEMES: [&str; 3] = ["https://", "http://", "ftp://"];

/// Find the extended autolinks in `text`. `before` is the character before
/// the text, if any, which decides whether a link may start at its first
/// byte.
pub fn find(text: &str, before: Option<char>) -> Vec<(Range<usize>, Bare)> {
    let mut scan = Scan {
        text,
        domains: Domains::default(),
        no_email: 0,
    };
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let previous = text[..at].chars().next_back().or(before);
        if let Some((end, kind)) = scan.link_at(at, previous) {
            found.push((at..end, kind));
            at = end;
            continue;
        }
        at += text[at..].chars().next().map_or(1, char::len_utf8);
    }
    found
}

/// A search for links in one text, from its start on.
///
/// A `_` can both come before a link and be part of a domain or an address,
/// so a link may start at many places in one run of such characters. What a
/// run holds is kept from one start to the next.
struct Scan<'a> {
    /// The text searched.
    text: &'a str,
    /// The domains of the run read last.
    domains: Domains,
    /// No address starts before this byte, past the place of the search.
    no_email: usize,
}

impl Scan<'_> {
    /// The end and kind of the autolink that starts at `at`, if one does,
    /// after `previous`.
    fn link_at(&mut self, at: usize, previous: Option<char>) -> Option<(usize, Bare)> {
        let starts =
            previous.is_none_or(|ch| ch.is_whitespace() || matches!(ch, '*' | '_' | '~' | '('));
        if !starts {
            return None;
        }
        let text = &self.text[at..];
        let (domain, kind) = if let Some(scheme) = SCHEMES
            .iter()
            .find(|scheme| starts_with_ignore_case(text, scheme))
        {
            (at + scheme.len(), Bare::Url)
        } else if starts_with_ignore_case(text, "www.") {
            (at, Bare::Www)
        } else {
            return self.email_end(at).map(|end| (end, Bare::Email));
        };
        let domain = self.domain_end(domain)?;
        Some((path_end(self.text, at, domain), kind))
    }

    /// The end of the valid domain that starts at `at`: dot-separated
    /// segments of letters, digits, `_`, and `-`, at least two, with no `_`
    /// in the last two.
    fn domain_end(&mut self, at: usize) -> Option<usize> {
        if !self.domains.run.contains(&at) {
            self.domains = Domains::read(self.text, at);
        }
        let valid = self.domains.starts.contains(&at) && !self.text[at..].starts_with('.');
        valid.then_some(self.domains.end)
    }

    /// The end of the email address that starts at `at`: a local part of
    /// letters, digits, `.`, `+`, `-`, and `_`, then `@` and a domain of at
    /// least two segments that does not end with `-` or `_`.
    fn email_end(&mut self, at: usize) -> Option<usize> {
        if at < self.no_email {
            return None;
        }
        let end = address_len(&self.text[at..]).map(|len| at + len);
        if end.is_none() {
            // Every start in the local part reads the same `@` and domain.
            self.no_email = at + local_len(&self.text[at..]);
        }
        end
    }
}

/// The domains that end where one run of domain characters ends.
#[derive(Default)]
struct Domains {
    /// The run, from the first place read in it.
    run: Range<usize>,
    /// Where each of its domains ends: at the run's end, less its last dots.
    end: usize,
    /// Where a valid domain starts, at any character but a dot.
    starts: Range<usize>,
}

impl Domains {
    /// Read the domains of the run in `text` that `at` is in.
    fn read(text: &str, at: usize) -> Self {
        let run = text[at..]
            .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.')))
            .map_or(text.len(), |len| at + len);
        let domain = text[at..run].trim_end_matches('.');
        let end = at + domain.len();
        // The start of the last segment, and of the one before it. A domain
        // that starts later has too few segments.
        let last = domain.rfind('.').map_or(0, |dot| dot + 1);
        let before = domain[..last.saturating_sub(1)]
            .rfind('.')
            .map_or(0, |dot| dot + 1);
        // A `_` in the last two segments, or an empty segment, is in every
        // domain that starts before it.
        let from = domain[before..]
            .rfind('_')
            .map(|underscore| before + underscore + 1)
            .max(domain.rfind("..").map(|dots| dots + 2))
            .unwrap_or(0);
        let starts = if from < last {
            at + from..at + last - 1
        } else {
            at..at
        };
        Self {
            run: at..run,
            end,
            starts,
        }
    }
}

/// Whether `text` starts with `prefix`, ignoring ASCII case.
fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Where the autolink that starts at `at`, and whose domain ends at `from`,
/// ends: at the first space, control character, or `<`, less trailing
/// punctuation, unbalanced closing parentheses, and a trailing entity
/// reference.
fn path_end(text: &str, at: usize, from: usize) -> usize {
    let mut end = text[from..]
        .find(|ch: char| ch.is_whitespace() || ch.is_control() || ch == '<')
        .map_or(text.len(), |len| from + len);
    let count = |paren: char| text[at..end].matches(paren).count();
    let mut unbalanced = count(')').saturating_sub(count('('));
    while end > from {
        let link = &text[from..end];
        if link.ends_with(')') && unbalanced > 0 {
            unbalanced -= 1;
            end -= 1;
        } else if link.ends_with(['?', '!', '.', ',', ':', '*', '_', '~']) {
            end -= 1;
        } else if let Some(entity) = trailing_entity(link) {
            end -= entity;
        } else {
            break;
        }
    }
    end
}

/// The length of an entity reference, `&name;`, that ends `link`.
fn trailing_entity(link: &str) -> Option<usize> {
    let body = link.strip_suffix(';')?;
    let amp = body.rfind('&')?;
    let name = &body[amp + 1..];
    (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then(|| link.len() - amp)
}

/// The length of the characters at the start of `text` that the local part
/// of an address may hold.
fn local_len(text: &str) -> usize {
    text.find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '+' | '-' | '_')))
        .unwrap_or(text.len())
}

/// The length of the email address that starts `text`, if one does.
fn address_len(text: &str) -> Option<usize> {
    let local = local_len(text);
    if local == 0 || text.as_bytes().get(local) != Some(&b'@') {
        return None;
    }
    let rest = &text[local + 1..];
    let len = rest
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_')))
        .unwrap_or(rest.len());
    let domain = rest[..len].trim_end_matches('.');
    let segments: Vec<&str> = domain.split('.').collect();
    let valid = segments.len() >= 2
        && segments.iter().all(|segment| !segment.is_empty())
        && !domain.ends_with(['-', '_']);
    valid.then(|| local + 1 + domain.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The links `find` gives, as text.
    fn links(text: &str) -> Vec<(&str, Bare)> {
        find(text, None)
            .into_iter()
            .map(|(range, kind)| (&text[range], kind))
            .collect()
    }

    #[test]
    fn urls_hosts_and_addresses_link() {
        assert_eq!(
            links("see https://example.com/a?b=1, www.example.org. and a@b.co!"),
            [
                ("https://example.com/a?b=1", Bare::Url),
                ("www.example.org", Bare::Www),
                ("a@b.co", Bare::Email),
            ]
        );
    }

    #[test]
    fn parentheses_balance_and_entities_stay_out() {
        assert_eq!(
            links("(see https://en.wikipedia.org/wiki/Markdown_(disambiguation))"),
            [(
                "https://en.wikipedia.org/wiki/Markdown_(disambiguation)",
                Bare::Url
            )]
        );
        assert_eq!(
            links("www.example.com/a&hl;"),
            [("www.example.com/a", Bare::Www)]
        );
    }

    #[test]
    fn a_link_starts_a_word_and_has_a_valid_domain() {
        assert!(links("xhttps://example.com").is_empty());
        assert!(links("www. alone").is_empty());
        assert!(links("www.ex_ample.com").is_empty());
        assert!(links("https://example").is_empty());
        assert_eq!(links("*www.example.com*"), [("www.example.com", Bare::Www)]);
        assert!(find("https://example.com", Some('x')).is_empty());
    }
}
