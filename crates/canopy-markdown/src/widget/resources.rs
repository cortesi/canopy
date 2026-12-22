//! What a document needs from its host and what the host answered, as one
//! machine: images, embedded notes, and whether each local link names
//! anything.

use std::{collections::HashMap, sync::Arc};

use canopy_widgets::image::RgbaImage;
use url::Url;

use crate::{
    document::{
        BlockKind, DocumentSnapshot, Link, LocalLink, ObjectKind, ParseLimits, ResolvedLink,
        parse_document,
    },
    host::{Resource, ResourceKind, ResourceRequest},
    presentation::{EmbedInfo, Supplied},
    source_store::SourceStore,
};

/// Resource requests awaiting replies at once.
const RESOURCE_LIMIT: usize = 8;
/// Resources one document asks for at most.
pub(super) const RESOURCE_TOTAL: usize = 512;
/// Paragraphs an embed takes from its note at most.
const EMBED_PARAGRAPHS: usize = 200;

/// A resource, by its kind and its destination as the document writes it.
type Key = (ResourceKind, String);

/// What the reader has done about one resource. It asks for one with no
/// state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Asked the host for it. With `again`, a recheck came while the answer
    /// was on its way, so the reader asks again once it arrives.
    Requested {
        /// Whether to ask again after the answer.
        again: bool,
    },
    /// Holds the host's answer; the request counted toward the bound.
    Answered,
    /// Never asked for, as for a remote image or one past the bound.
    Skipped,
}

/// What an answer changed, so the document lays out again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Change {
    /// Whether a local link names anything.
    Links,
    /// What an image block or an embed shows.
    Embed {
        /// The image that the blocks of a destination paint.
        image: Option<(String, Arc<RgbaImage>)>,
    },
}

/// The resources of one document: what the reader asked its host for, and
/// what the host supplied. An edit of the document keeps them, and a new
/// document starts with none.
#[derive(Debug, Default)]
pub(super) struct Resources {
    /// What the reader has done about each resource.
    states: HashMap<Key, State>,
    /// The requests that await the host's answer, by id, with the resource
    /// that each names and its target.
    waiting: HashMap<u64, (Key, LocalLink)>,
    /// The requests that count toward the document's bound.
    asked: usize,
    /// What the host supplied for embeds and links, for layout.
    supplied: Arc<Supplied>,
}

impl Resources {
    /// Return the requests for what `document` needs and has not asked for:
    /// each image block's image, each embed's note, and whether each local
    /// link names anything. A resource that `base` resolves to a remote one
    /// is never asked for, nor one past the document's bound. At most a few
    /// requests wait at once, and an answer makes room for the next.
    /// `last_id` is the last request id of the reader, which this advances.
    pub(super) fn wants(
        &mut self,
        document: &DocumentSnapshot,
        base: Option<&Url>,
        last_id: &mut u64,
    ) -> Vec<ResourceRequest> {
        let mut requests = Vec::new();
        for (kind, link) in needs(document) {
            let key = (kind, link.destination.clone());
            if self.states.contains_key(&key) {
                continue;
            }
            if self.waiting.len() >= RESOURCE_LIMIT {
                break;
            }
            let target = match link.resolve(base) {
                ResolvedLink::Local(target) if self.asked < RESOURCE_TOTAL => target,
                // A remote resource, and one past the bound, keep their text.
                _ => {
                    self.states.insert(key, State::Skipped);
                    continue;
                }
            };
            self.states
                .insert(key.clone(), State::Requested { again: false });
            self.asked += 1;
            *last_id += 1;
            self.waiting.insert(*last_id, (key, target.clone()));
            requests.push(ResourceRequest {
                id: *last_id,
                epoch: document.source.epoch,
                target,
                destination: link.destination.clone(),
                kind,
            });
        }
        requests
    }

    /// Whether `document` still waits for a resource: one not yet asked for,
    /// or asked for and unanswered.
    pub(super) fn pending(&self, document: &DocumentSnapshot) -> bool {
        needs(document).any(|(kind, link)| {
            matches!(
                self.states.get(&(kind, link.destination.clone())),
                None | Some(State::Requested { .. })
            )
        })
    }

    /// Take the host's answer to request `id`, and return what it changed. An
    /// answer to a request that does not wait changes nothing, and neither
    /// does a link check that finds what the last one did.
    pub(super) fn answer(&mut self, id: u64, resource: Resource) -> Option<Change> {
        let (key, target) = self.waiting.remove(&id)?;
        if self.states.get(&key) == Some(&State::Requested { again: true }) {
            // A recheck came while this answer was on its way, so the answer
            // shows and the reader asks again.
            self.states.remove(&key);
            self.asked = self.asked.saturating_sub(1);
        } else {
            self.states.insert(key.clone(), State::Answered);
        }
        let (kind, destination) = key;
        if kind == ResourceKind::Link {
            let missing = matches!(resource, Resource::Missing);
            if missing == self.link_missing(&destination) {
                return None;
            }
            let links = &mut Arc::make_mut(&mut self.supplied).missing_links;
            if missing {
                links.insert(destination);
            } else {
                links.remove(&destination);
            }
            return Some(Change::Links);
        }
        let mut image = None;
        let embed = match resource {
            Resource::Image(pixels) => {
                let info = EmbedInfo::Size {
                    width: pixels.width(),
                    height: pixels.height(),
                };
                image = Some((destination.clone(), pixels));
                info
            }
            Resource::Text(text) => {
                EmbedInfo::Text(embedded_section(&text, target.fragment.as_deref()).into())
            }
            Resource::Missing => EmbedInfo::Failed("not found".into()),
            Resource::Found => EmbedInfo::Failed("nothing to show".into()),
            Resource::Failed(reason) => EmbedInfo::Failed(reason),
        };
        Arc::make_mut(&mut self.supplied)
            .embeds
            .insert(destination, embed);
        Some(Change::Embed { image })
    }

    /// Ask again for the resources that `stale` picks, by kind and
    /// destination. What the host supplied stays until the new answers. A
    /// request in flight is asked again once its answer arrives, and a
    /// skipped resource stays skipped.
    pub(super) fn recheck(&mut self, stale: impl Fn(ResourceKind, &str) -> bool) {
        let asked = &mut self.asked;
        self.states.retain(|(kind, destination), state| {
            if !stale(*kind, destination) {
                return true;
            }
            match state {
                State::Answered => {
                    // What is asked again counts toward the bound again.
                    *asked = asked.saturating_sub(1);
                    false
                }
                State::Requested { again } => {
                    *again = true;
                    true
                }
                State::Skipped => true,
            }
        });
    }

    /// Whether the host found nothing that a local link to `destination`
    /// names.
    pub(super) fn link_missing(&self, destination: &str) -> bool {
        self.supplied.missing_links.contains(destination)
    }

    /// What the host supplied for embeds and links, for layout.
    pub(super) fn supplied(&self) -> &Arc<Supplied> {
        &self.supplied
    }
}

/// What a document needs from its host: each link object's resource kind
/// (an image block's image, an embed's note, or a link check) and its link.
fn needs(document: &DocumentSnapshot) -> impl Iterator<Item = (ResourceKind, &Link)> {
    document.objects.iter().filter_map(|object| {
        let ObjectKind::Link(link) = &object.kind else {
            return None;
        };
        let kind = document
            .unit_position(object.unit_id)
            .and_then(|index| document.blocks.get(index))
            .map_or(ResourceKind::Link, |block| match &block.kind {
                BlockKind::Image(_) => ResourceKind::Image,
                BlockKind::Embed(_) => ResourceKind::Note,
                _ => ResourceKind::Link,
            });
        Some((kind, link))
    })
}

/// The readable paragraphs of the section of `text` that `anchor` names: a
/// block by its `^id`, a heading and what follows it up to the next heading
/// as high, or the whole note without an anchor. A heading keeps its `#`
/// markers.
fn embedded_section(text: &str, anchor: Option<&str>) -> Vec<String> {
    let Ok(store) = SourceStore::complete(text.to_owned()) else {
        return Vec::new();
    };
    let document = parse_document(&store.snapshot(), &ParseLimits::default(), None);
    let range = match anchor {
        Some(anchor) => canopy_xmark::section(text, anchor),
        None => Some(0..text.len()),
    };
    let Some(range) = range else {
        return Vec::new();
    };
    document
        .blocks
        .iter()
        .zip(&document.units)
        .filter(|(block, _)| block.source.start >= range.start && block.source.end <= range.end)
        .map(|(block, unit)| match block.kind {
            BlockKind::Heading { level } => {
                format!("{} {}", "#".repeat(usize::from(level)), unit.text)
            }
            _ => unit.text.clone(),
        })
        .take(EMBED_PARAGRAPHS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::parse;

    /// An image of 4 by 2 pixels.
    fn image() -> Arc<RgbaImage> {
        Arc::new(RgbaImage::new(4, 2))
    }

    /// The resources of a document that needs one link check, for `n`, in the
    /// state that `state` names, and the id of the request that waits.
    fn in_state(state: &str) -> (DocumentSnapshot, Resources, u64) {
        let text = if state == "skipped" {
            "<https://a.test>\n"
        } else {
            "[[n]]\n"
        };
        let document = parse(text);
        let mut resources = Resources::default();
        let mut id = 0;
        if state != "unasked" {
            resources.wants(&document, None, &mut id);
        }
        if state == "again" {
            resources.recheck(|_, _| true);
        }
        if state == "answered" {
            resources.answer(id, Resource::Found);
        }
        assert_eq!(name(&resources), state);
        (document, resources, id)
    }

    /// The name of the state of the only resource of `resources`.
    fn name(resources: &Resources) -> &'static str {
        match resources.states.values().next() {
            None => "unasked",
            Some(State::Requested { again: false }) => "requested",
            Some(State::Requested { again: true }) => "again",
            Some(State::Answered) => "answered",
            Some(State::Skipped) => "skipped",
        }
    }

    #[test]
    fn each_event_moves_each_state() {
        // (state, whether it is pending, after a want and what that asks,
        // after an answer, after a recheck)
        for (state, pending, (want, asks), answer, recheck) in [
            ("unasked", true, ("requested", 1), "unasked", "unasked"),
            ("requested", true, ("requested", 0), "answered", "again"),
            ("again", true, ("again", 0), "unasked", "again"),
            ("answered", false, ("answered", 0), "answered", "unasked"),
            ("skipped", false, ("skipped", 0), "skipped", "skipped"),
        ] {
            let (document, mut resources, mut id) = in_state(state);
            assert_eq!(resources.pending(&document), pending, "{state}");
            let requests = resources.wants(&document, None, &mut id);
            assert_eq!(requests.len(), asks, "a want from {state}");
            assert_eq!(name(&resources), want, "a want from {state}");

            let (_, mut resources, id) = in_state(state);
            resources.answer(id, Resource::Found);
            assert_eq!(name(&resources), answer, "an answer from {state}");

            let (_, mut resources, _) = in_state(state);
            resources.recheck(|_, _| false);
            assert_eq!(name(&resources), state, "a recheck of others");
            resources.recheck(|kind, destination| (kind, destination) == (ResourceKind::Link, "n"));
            let expected = if state == "skipped" { state } else { recheck };
            assert_eq!(name(&resources), expected, "a recheck from {state}");
            // What the reader asks for again leaves the bound.
            let counted = usize::from(!matches!(expected, "unasked" | "skipped"));
            assert_eq!(resources.asked, counted, "a recheck from {state}");
        }
    }

    #[test]
    fn an_answer_reports_what_it_changed() {
        let failed = |reason: &str| Some(EmbedInfo::Failed(reason.into()));
        let embed = Change::Embed { image: None };
        // (what the document needs, the answer, the change, whether the link
        // is missing, what the embed shows)
        for (text, resource, change, missing, shows) in [
            ("[[n]]", Resource::Found, None, false, None),
            ("[[n]]", Resource::Missing, Some(Change::Links), true, None),
            ("[[n]]", Resource::Failed("no".into()), None, false, None),
            (
                "![[n#B]]",
                Resource::Text("# A\n\na\n\n# B\n\nb\n".into()),
                Some(embed.clone()),
                false,
                Some(EmbedInfo::Text(["# B".into(), "b".into()].into())),
            ),
            (
                "![[n]]",
                Resource::Missing,
                Some(embed.clone()),
                false,
                failed("not found"),
            ),
            (
                "![[n]]",
                Resource::Found,
                Some(embed.clone()),
                false,
                failed("nothing to show"),
            ),
            (
                "![[n]]",
                Resource::Failed("no".into()),
                Some(embed),
                false,
                failed("no"),
            ),
            (
                "![a](n)",
                Resource::Image(image()),
                Some(Change::Embed {
                    image: Some(("n".into(), image())),
                }),
                false,
                Some(EmbedInfo::Size {
                    width: 4,
                    height: 2,
                }),
            ),
        ] {
            let mut resources = Resources::default();
            let mut id = 0;
            let requests = resources.wants(&parse(text), None, &mut id);
            assert_eq!(requests.len(), 1, "{text}");
            assert_eq!(resources.answer(id + 1, resource.clone()), None);
            assert_eq!(resources.answer(id, resource.clone()), change, "{text}");
            assert_eq!(resources.answer(id, resource), None, "a second answer");
            let destination = &requests[0].destination;
            assert_eq!(resources.link_missing(destination), missing, "{text}");
            let shown = resources.supplied().embeds.get(destination);
            assert_eq!(shown, shows.as_ref(), "{text}");
        }
    }

    #[test]
    fn a_link_check_changes_only_a_new_result() {
        let document = parse("[[n]]\n");
        let mut resources = Resources::default();
        let mut id = 0;
        for (resource, change) in [
            (Resource::Missing, Some(Change::Links)),
            (Resource::Missing, None),
            (Resource::Found, Some(Change::Links)),
            (Resource::Found, None),
        ] {
            assert_eq!(resources.wants(&document, None, &mut id).len(), 1);
            assert_eq!(resources.answer(id, resource.clone()), change);
            assert_eq!(
                resources.link_missing("n"),
                matches!(resource, Resource::Missing)
            );
            resources.recheck(|_, _| true);
        }
    }

    #[test]
    fn a_few_requests_wait_at_once_and_no_id_repeats() {
        let text: String = (0..20).map(|n| format!("[[n{n}]]\n\n")).collect();
        let document = parse(&text);
        let mut resources = Resources::default();
        // The reader made requests for another document before.
        let mut id = 7;
        let first = resources.wants(&document, None, &mut id);
        assert_eq!(
            first.iter().map(|request| request.id).collect::<Vec<_>>(),
            (8..8 + RESOURCE_LIMIT as u64).collect::<Vec<_>>()
        );
        assert!(resources.wants(&document, None, &mut id).is_empty());
        resources.answer(first[3].id, Resource::Found);
        let next = resources.wants(&document, None, &mut id);
        assert_eq!(next.len(), 1);
        assert_eq!(
            (next[0].id, next[0].destination.as_str(), next[0].epoch),
            (first.last().unwrap().id + 1, "n8", document.source.epoch)
        );
    }

    #[test]
    fn an_embedded_section_is_cut_by_its_anchor() {
        let note = "# Top\n\nIntro.\n\n## Plans\n\nShip it. ^ship\n\n### Detail\n\nMore.\n\n## Later\n\nNot now.\n";
        assert_eq!(
            embedded_section(note, Some("Plans")),
            ["## Plans", "Ship it.", "### Detail", "More."]
        );
        assert_eq!(embedded_section(note, Some("^ship")), ["Ship it."]);
        assert_eq!(embedded_section(note, None).len(), 8);
        assert!(embedded_section(note, Some("Missing")).is_empty());
    }
}
