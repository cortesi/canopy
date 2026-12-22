//! Typed callbacks: the arguments that their calls carry, and the node that
//! takes them.

use std::collections::BTreeMap;

use super::*;
use crate::{
    ViewContext,
    commands::{ArgValue, Callback, CommandArgs, CommandTarget, ToArgValue},
    derive_commands,
    error::Result,
    input::{Event, ModalOptions},
    layout::Layout,
    widget::Widget,
};

/// A widget with an event, as the stock ones have.
struct Emitter {
    /// Takes the word of each event.
    on_say: Callback<String>,
}

impl Widget for Emitter {}

/// A host that records what its callbacks deliver.
#[derive(Default)]
struct Host {
    /// The words of each command that ran, in order.
    log: Vec<String>,
}

#[derive_commands]
impl Host {
    /// Record a word.
    #[command]
    fn hear(&mut self, word: String) {
        self.log.push(word);
    }

    /// Record `side`, a word if there is one, and whether an event is in
    /// scope, which the runtime gives.
    #[command]
    fn hear_from(&mut self, side: String, word: Option<String>, event: Option<Event>) {
        self.log.push(side);
        self.log.extend(word);
        self.log.extend(event.map(|_| "event".to_owned()));
    }

    /// Record an event that carries nothing.
    #[command]
    fn ring(&mut self) {
        self.log.push("ring".to_owned());
    }
}

impl Widget for Host {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

/// Two hosts of one type under the root, the second of which has an emitter
/// that tells it words.
struct Site {
    /// The application.
    canopy: Canopy,
    /// The host that a search of the tree finds first.
    first: NodeId,
    /// The host that made the callback.
    second: NodeId,
    /// The widget in the second host.
    emitter: NodeId,
}

impl Site {
    /// Build the site.
    fn new() -> Result<Self> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<Host>())
            .build()?;
        let (first, second) = canopy.with_root_context(|ctx| {
            let first = ctx.add_child(ctx.node_id(), Host::default())?;
            let second = ctx.add_child(ctx.node_id(), Host::default())?;
            Ok((first.into(), second.into()))
        })?;
        let emitter = canopy.with_context(second, |ctx| {
            let on_say = Host::callback_hear(ctx);
            ctx.add_child(ctx.node_id(), Emitter { on_say })
        })?;
        Ok(Self {
            canopy,
            first,
            second,
            emitter: emitter.into(),
        })
    }

    /// Post `word` from the emitter, and run `edit` before the call runs.
    fn say(&mut self, word: &str, edit: impl FnOnce(&mut Core) -> Result<()>) -> Result<()> {
        let emitter = self.emitter;
        self.canopy.with_dispatch_boundary(|canopy| {
            canopy.with_context(emitter, |ctx| {
                let call = ctx.with_widget(emitter, |emitter: &Emitter| {
                    Ok(emitter.on_say.call(word.to_owned()))
                })?;
                ctx.post(&call)
            })?;
            edit(&mut canopy.core)
        })
    }

    /// Return what `host` recorded.
    fn log(&self, host: NodeId) -> Vec<String> {
        self.canopy
            .with_root_view(|ctx| ctx.with_widget(host, |host: &Host| Ok(host.log.clone())))
            .expect("the host is readable")
    }
}

#[test]
fn a_call_carries_the_value_under_the_name_that_the_command_gives_it() -> Result<()> {
    let mut site = Site::new()?;
    let second = site.second;
    let named = |args: &[(&str, ArgValue)]| {
        CommandArgs::Named(
            args.iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
        )
    };
    let (hear, hear_from, ring) = site.canopy.with_context(second, |ctx| {
        Ok((
            Host::callback_hear(ctx),
            Host::callback_hear_from(ctx, "left".to_owned()),
            Host::callback_ring(ctx),
        ))
    })?;

    let call = hear.call("one".to_owned());
    assert_eq!(call.id, Host::spec_hear().id);
    assert_eq!(call.target, Some(CommandTarget::Exact(second)));
    assert_eq!(call.args, named(&[("word", "one".to_arg_value())]));

    // The event of the runtime follows the last argument that a caller gives.
    let bound = hear_from.call(Some("two".to_owned()));
    let side = ("side", "left".to_arg_value());
    assert_eq!(
        bound.args,
        named(&[side.clone(), ("word", "two".to_arg_value())])
    );
    let none = hear_from.call(None);
    assert_eq!(none.args, named(&[side, ("word", ArgValue::Null)]));
    assert_eq!(ring.call(()).args, named(&[]));

    site.canopy.with_context(site.first, |ctx| {
        for call in [&call, &bound, &none, &ring.call(())] {
            ctx.post(call)?;
        }
        Ok(())
    })?;
    assert_eq!(site.log(second), ["one", "left", "two", "left", "ring"]);
    assert!(site.log(site.first).is_empty());
    Ok(())
}

#[test]
fn a_callback_without_a_value_never_encodes_it() -> Result<()> {
    /// A value that no argument can hold.
    struct Unencodable;

    let mut site = Site::new()?;
    let ring = site
        .canopy
        .with_context(site.second, |ctx| Ok(Host::callback_ring(ctx)))?;
    let secret: Callback<String> = ring.clone().without_value();
    let call = secret.call("sk-123".to_owned());
    assert_eq!(call.args, CommandArgs::Named(BTreeMap::new()));
    assert!(!format!("{secret:?} {call:?}").contains("sk-123"));
    assert_eq!(ring.without_value().call(Unencodable), call);
    Ok(())
}

#[test]
fn a_callback_runs_on_the_node_that_made_it() -> Result<()> {
    let mut site = Site::new()?;
    let (first, second) = (site.first, site.second);
    site.say("shown", |_| Ok(()))?;
    assert_eq!(site.log(second), ["shown"], "another host comes first");

    site.say("covered", |core| {
        core.open_modal(ModalOptions::new(core.root, first, first))
            .map(|_| ())
    })?;
    assert_eq!(site.log(second), ["shown", "covered"]);

    site.say("hidden", |core| core.set_hidden(second, true).map(|_| ()))?;
    assert_eq!(site.log(second), ["shown", "covered", "hidden"]);
    assert!(site.log(first).is_empty());
    Ok(())
}

#[test]
fn a_callback_outlives_its_widget_and_not_its_host() -> Result<()> {
    let mut site = Site::new()?;
    let (second, emitter) = (site.second, site.emitter);
    site.say("last", |core| core.remove_subtree(emitter))?;
    assert_eq!(site.log(second), ["last"], "the widget is gone");

    let mut site = Site::new()?;
    let second = site.second;
    site.say("lost", |core| core.replace_subtree(second, Host::default()))?;
    assert!(site.log(second).is_empty(), "another widget has the node");

    let mut site = Site::new()?;
    let second = site.second;
    site.say("lost", |core| core.remove_subtree(second))?;
    assert!(site.log(site.first).is_empty(), "no other host takes it");
    assert!(site.canopy.notices().is_empty());
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(
    expected = "callback host::hear made in the context of /root/host/emitter, which \
                does not own it; make it with the context of its host, /root/host"
)]
fn a_callback_made_in_the_context_of_a_child_names_both_nodes() {
    let mut site = Site::new().expect("the site builds");
    let made = site
        .canopy
        .with_context(site.emitter, |ctx| Ok(Host::callback_hear(ctx)));
    drop(made);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(
    expected = "callback host::hear made in the context of /root/renamed, which does not own \
                it; make it with the context of its host, after `Setup::add_commands` registers \
                the widget type of the host"
)]
fn a_callback_of_an_unregistered_host_names_the_missing_registration() {
    let mut canopy = CanopyBuilder::new().build().expect("an empty app builds");
    let made = canopy.with_root_context(|ctx| {
        // The name of a node does not say what its widget is.
        let host = ctx.add_child(ctx.node_id(), Host::default().named("renamed"))?;
        ctx.with_widget_mut(host, |_: &mut Host, ctx| Ok(Host::callback_hear(ctx)))
    });
    drop(made);
}
