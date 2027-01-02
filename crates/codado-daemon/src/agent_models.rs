//! Which models a session's agents may use (docs/TEAMS_PLAN.md, "Which models, and how much they
//! can hold").
//!
//! The user picks the list where the chat's own model is (`meta.agent_options.models`; a new chat
//! starts with `agent_models` of config.toml). An empty list changes nothing: an agent runs on its
//! lead's model or on the one `task` names. With a list, `task.model` must be one of it, and codado
//! moves an agent whose start would fill much of its model to a larger one of the list.
//!
//! The lead reads the list in its context block ([`render`]), never in the system prompt or a tool
//! description: those stay the same bytes for every session, for the provider's prompt cache.

use crate::hub::HubInner;
use codado_core::protocol::AgentOptions;
use codado_core::{ContextSource, ModelInfo, ModelRef, SessionId};
use codado_provider::ProviderRegistry;

/// The most models a list holds: choosing among described options gets worse past about this many.
pub(crate) const MAX_MODELS: usize = 20;

/// A start that fills more than this share (percent) of a model goes to a larger one.
const ROOMY_PERCENT: u64 = 50;

/// A list as it can be stored: no duplicates, at most [`MAX_MODELS`].
pub(crate) fn clean(models: Vec<ModelRef>) -> Result<Vec<ModelRef>, String> {
    let mut out: Vec<ModelRef> = Vec::with_capacity(models.len());
    for m in models {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    if out.len() > MAX_MODELS {
        return Err(format!("at most {MAX_MODELS} models for agents (got {})", out.len()));
    }
    Ok(out)
}

/// The list that holds for `session`: its group's root has it, so agents that start agents keep
/// to it too.
pub(crate) async fn of_group(hub: &HubInner, session: &SessionId) -> Vec<ModelRef> {
    let root = hub.agents.root_of(session);
    let meta = match hub.live_shared(&root) {
        Some(shared) => Some(shared.lock().session.meta.clone()),
        None => hub.store.get_session(&root).await.ok().flatten().map(|s| s.meta),
    };
    meta.map(|m| AgentOptions::from_meta(&m).models).unwrap_or_default()
}

/// One model of a list: what is known of it, or why it cannot be used now.
#[derive(Clone, Debug)]
pub(crate) struct Listed {
    pub model: ModelRef,
    pub info: Result<ModelInfo, &'static str>,
}

/// Looks the models of a list up. One whose provider is gone or has no key, or that its provider's
/// own list no longer has, cannot be used.
pub(crate) fn look_up(hub: &HubInner, models: &[ModelRef]) -> Vec<Listed> {
    let registry = hub.providers();
    let config = hub.config();
    models
        .iter()
        .map(|m| {
            let keyless = config.providers.get(&m.provider).is_some_and(|c| c.api_key_env.is_some())
                && hub.provider_status(&m.provider).is_some_and(|s| !s.has_api_key);
            let info = if keyless { Err("its provider has no key") } else { known(&registry, m) };
            Listed { model: m.clone(), info }
        })
        .collect()
}

fn known(registry: &ProviderRegistry, m: &ModelRef) -> Result<ModelInfo, &'static str> {
    let (Some(provider), Some(info)) = (registry.get(&m.provider), registry.model_info(m)) else {
        return Err("its provider was removed");
    };
    // Nothing describes it although the provider told what it has.
    if info.source == "synthesized" && provider.models().iter().any(|x| x.source == "discovered") {
        return Err("its provider no longer has it");
    }
    Ok(info)
}

fn usable(list: &[Listed]) -> impl Iterator<Item = (&ModelRef, &ModelInfo)> {
    list.iter().filter_map(|l| l.info.as_ref().ok().map(|i| (&l.model, i)))
}

/// Whether the sizes differ, so that there is something to choose by.
fn sizes_differ(list: &[Listed]) -> bool {
    let mut sizes = usable(list).map(|(_, i)| i.context_window);
    sizes.next().is_some_and(|first| sizes.any(|s| s != first))
}

/// `131k`, `1M`, `1.5M`.
pub(crate) fn size(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", tokens / 1_000),
        _ => format!("{}M", (tokens as f64 / 100_000.0).floor() / 10.0),
    }
}

/// One line per usable model: reference, size (when the sizes differ), price, what it can do.
fn lines(list: &[Listed]) -> Vec<String> {
    let sizes = sizes_differ(list);
    usable(list)
        .map(|(m, i)| {
            let mut facts = Vec::new();
            if sizes {
                let assumed = if i.context_source == Some(ContextSource::Assumed) { " (assumed)" } else { "" };
                facts.push(format!("{} context{assumed}", size(i.context_window)));
            }
            if let Some(p) = &i.pricing {
                facts.push(format!("${} in / ${} out per 1M tokens", p.input_per_mtok, p.output_per_mtok));
            }
            facts.push(if i.supports_images { "sees pictures" } else { "no pictures" }.to_owned());
            if !i.supports_tools {
                facts.push("no tools".to_owned());
            }
            // Provider text: one line, nothing that could close the block.
            let name: String = m.to_string().chars().map(|c| if c.is_control() || matches!(c, '<' | '>') { ' ' } else { c }).collect();
            format!("- {name}: {}", facts.join(", "))
        })
        .collect()
}

/// Models a refusal names: enough to choose from, not a whole catalog.
const MAX_NAMED: usize = 12;

/// What a lead may name instead of a model that does not exist, when the user made no list: models
/// of the providers that can be used, its own provider's first, then the cheapest.
pub(crate) fn instead(hub: &HubInner, lead: &ModelRef) -> String {
    let all: Vec<ModelRef> = hub.providers().list_models().iter().map(ModelInfo::model_ref).collect();
    name_some(look_up(hub, &all), lead)
}

fn name_some(mut list: Vec<Listed>, lead: &ModelRef) -> String {
    list.retain(|l| l.info.as_ref().is_ok_and(|i| i.supports_tools));
    let price = |l: &Listed| l.info.as_ref().ok().and_then(|i| i.pricing.as_ref()).map_or(f64::MAX, |p| p.input_per_mtok);
    list.sort_by(|a, b| (a.model.provider != lead.provider).cmp(&(b.model.provider != lead.provider)).then(price(a).total_cmp(&price(b))));
    let more = list.len().saturating_sub(MAX_NAMED);
    list.truncate(MAX_NAMED);
    if list.is_empty() {
        return format!("Omit model: the agent then runs on {lead}.");
    }
    let more = if more > 0 { format!("\n({more} more)") } else { String::new() };
    format!("Omit model to use {lead}, or choose one of these:\n{}{more}", lines(&list).join("\n"))
}

/// The list as the lead's context has it; `None` for an empty one.
pub(crate) fn render(list: &[Listed], lead: &ModelRef) -> Option<String> {
    if list.is_empty() {
        return None;
    }
    let lines = lines(list);
    if lines.is_empty() {
        return Some(format!("<agent_models>\nNone of the models the user chose for agents can be used now: agents run on {lead}.\n</agent_models>"));
    }
    let default = pick_default(list, lead).unwrap_or(lead);
    let by_size = if sizes_differ(list) { " Give small jobs a small model, and a job with many files to read a larger one." } else { "" };
    Some(format!(
        "<agent_models>\nYour agents may use these models (`model` of task); without one an agent gets {default}.{by_size}\n{}\n</agent_models>",
        lines.join("\n")
    ))
}

/// Without a choice: the lead's own model when it is in the list, else the first usable one, with
/// tools if there is such a one (an agent without them can only talk).
fn pick_default<'a>(list: &'a [Listed], lead: &ModelRef) -> Option<&'a ModelRef> {
    let first = |f: &dyn Fn(&ModelRef, &ModelInfo) -> bool| usable(list).find(|(m, i)| f(m, i)).map(|(m, _)| m);
    first(&|m, _| m == lead).or_else(|| first(&|_, i| i.supports_tools)).or_else(|| first(&|_, _| true))
}

/// Without a list, whether `asked` can be used: what the lead reads when it cannot. A provider that
/// does not tell which models it has is believed, and so is the lead's own model, which runs.
pub(crate) fn usable_or_say(hub: &HubInner, lead: &ModelRef, asked: &ModelRef) -> Result<(), String> {
    if asked == lead {
        return Ok(());
    }
    match look_up(hub, std::slice::from_ref(asked)).pop().map(|l| l.info) {
        Some(Err(why)) => Err(format!("Error: {asked} cannot be used ({why}). {}", instead(hub, lead))),
        _ => Ok(()),
    }
}

/// The model of the list a `task` call names: exactly, in another case, or by its id alone.
fn find<'a>(list: &'a [Listed], asked: &ModelRef) -> Option<&'a Listed> {
    let text = asked.to_string();
    list.iter().find(|l| &l.model == asked).or_else(|| list.iter().find(|l| l.model.to_string().eq_ignore_ascii_case(&text))).or_else(|| {
        let mut same = list.iter().filter(|l| l.model.model.eq_ignore_ascii_case(&text));
        same.next().filter(|_| same.next().is_none())
    })
}

/// The model an agent starts on, and what to tell the lead about it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Choice {
    pub model: ModelRef,
    pub note: Option<String>,
}

/// Chooses from a list that is not empty: `asked` (refused, with the list, when it is not in it) or
/// the default; the lead's model when the chosen one, or the whole list, is gone.
pub(crate) fn choose(list: &[Listed], lead: &ModelRef, asked: Option<&ModelRef>) -> Result<Choice, String> {
    let Some(asked) = asked else {
        return Ok(match pick_default(list, lead) {
            Some(m) => Choice { model: m.clone(), note: None },
            None => Choice {
                model: lead.clone(),
                note: Some(format!("None of the models the user chose for agents can be used now, so it runs on {lead}.")),
            },
        });
    };
    match find(list, asked) {
        Some(Listed { model, info: Ok(_) }) => Ok(Choice { model: model.clone(), note: None }),
        Some(Listed { model, info: Err(why) }) => {
            Ok(Choice { model: lead.clone(), note: Some(format!("{model} cannot be used now ({why}), so it runs on {lead}.")) })
        }
        None if usable(list).next().is_none() => Ok(Choice {
            model: lead.clone(),
            note: Some(format!("None of the models the user chose for agents can be used now, so it runs on {lead}.")),
        }),
        None => Err(format!(
            "Error: {asked} is not one of the models this session's agents may use. Choose one of these, or omit model:\n{}",
            lines(list).join("\n")
        )),
    }
}

/// The model of an agent whose type may name some (`wanted`, in its order) or a least size
/// (`context`), when the lead named none: the first one that can be used and is in the list (when
/// there is one); then, when it holds less than the type needs, the smallest of the list that holds
/// enough. `lead_size`: what the lead's own model holds.
pub(crate) fn for_type(list: &[Listed], lead: &ModelRef, wanted: &[Listed], context: Option<u64>, lead_size: Option<u64>) -> Choice {
    let allowed = |m: &ModelRef| list.is_empty() || usable(list).any(|(l, _)| l == m);
    let named = usable(wanted).find(|(m, _)| allowed(m));
    let mut choice = match named {
        Some((m, _)) => Choice { model: m.clone(), note: None },
        None => {
            let mut c = if list.is_empty() { Choice { model: lead.clone(), note: None } } else { choose(list, lead, None).unwrap_or_else(|_| Choice { model: lead.clone(), note: None }) };
            if !wanted.is_empty() && c.note.is_none() && c.model != wanted[0].model {
                c.note = Some(format!("It runs on {}: none of the models its type names can be used here.", c.model));
            }
            c
        }
    };
    let Some(need) = context else { return choice };
    let holds = |m: &ModelRef| usable(wanted).chain(usable(list)).find(|(l, _)| *l == m).map(|(_, i)| i.context_window).or(lead_size.filter(|_| m == lead));
    if holds(&choice.model).is_none_or(|s| s >= need) {
        return choice;
    }
    // Among the type's own models first, then in the whole list.
    let smallest = |of: &[Listed]| usable(of).filter(|(m, i)| allowed(m) && i.context_window >= need && i.supports_tools).min_by_key(|(_, i)| i.context_window).map(|(m, _)| m.clone());
    match smallest(wanted).or_else(|| smallest(list)) {
        Some(m) => choice = Choice { model: m, note: None },
        None => choice.note = Some(format!("It runs on {}, which holds less than the {} its type asks for: there is no larger model for agents here.", choice.model, size(need))),
    }
    choice
}

/// Moves a choice to a larger model when `start` tokens (what the agent's first request holds)
/// would fill more than about half of it: the smallest of the list it fits well, else the largest.
pub(crate) fn make_room(list: &[Listed], choice: Choice, start: u64) -> Choice {
    let Some((_, now)) = usable(list).find(|(m, _)| **m == choice.model) else { return choice };
    let fits = |i: &ModelInfo| start.saturating_mul(100) <= i.context_window.saturating_mul(ROOMY_PERCENT);
    if fits(now) {
        return choice;
    }
    let mut larger: Vec<(&ModelRef, &ModelInfo)> =
        usable(list).filter(|(_, i)| i.context_window > now.context_window && i.supports_tools).collect();
    larger.sort_by_key(|(_, i)| i.context_window);
    let Some((model, info)) = larger.iter().find(|(_, i)| fits(i)).or(larger.last()).copied() else { return choice };
    Choice {
        model: model.clone(),
        note: Some(format!(
            "It runs on {model} ({} context) instead of {}: it starts with about {} tokens, more than half of the {} that one holds.",
            size(info.context_window),
            choice.model,
            size(start),
            size(now.context_window)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::Pricing;

    fn listed(r: &str, context: u64) -> Listed {
        let model: ModelRef = r.parse().unwrap();
        let info = ModelInfo {
            provider: model.provider.clone(),
            id: model.model.clone(),
            display_name: r.into(),
            context_window: context,
            max_output_tokens: 8_000,
            supports_images: r.contains("vision"),
            supports_reasoning: false,
            supports_tools: true,
            effort_levels: Vec::new(),
            pricing: Some(Pricing { input_per_mtok: 0.5, cache_hit_per_mtok: 0.1, output_per_mtok: 2.0 }),
            source: "discovered".into(),
            context_source: None,
        };
        Listed { model, info: Ok(info) }
    }

    fn gone(r: &str) -> Listed {
        Listed { model: r.parse().unwrap(), info: Err("its provider was removed") }
    }

    fn m(r: &str) -> ModelRef {
        r.parse().unwrap()
    }

    #[test]
    fn the_default_can_use_tools() {
        let mut talker = listed("a/talker", 128_000);
        talker.info.as_mut().unwrap().supports_tools = false;
        let list = [talker.clone(), listed("a/worker", 128_000)];
        assert_eq!(pick_default(&list, &m("a/lead")), Some(&m("a/worker")));
        assert_eq!(pick_default(&list, &m("a/talker")), Some(&m("a/talker")), "the lead's own");
        assert_eq!(pick_default(&[talker], &m("a/lead")), Some(&m("a/talker")), "better than none");
    }

    #[test]
    fn the_list_says_sizes_only_when_they_differ() {
        assert_eq!(render(&[], &m("a/lead")), None, "an empty list costs nothing");
        let same = render(&[listed("a/one", 128_000), listed("a/vision", 128_000)], &m("a/lead")).unwrap();
        assert!(!same.contains("128k") && !same.contains("larger"), "{same}");
        assert!(same.contains("- a/one: $0.5 in / $2 out per 1M tokens, no pictures") && same.contains("without one an agent gets a/one"), "{same}");
        let mut big = listed("a/vision", 1_048_576);
        big.info.as_mut().unwrap().context_source = Some(ContextSource::Assumed);
        let differ = render(&[listed("a/one", 128_000), big, gone("b/x")], &m("a/vision")).unwrap();
        assert!(differ.contains("- a/one: 128k context, ") && differ.contains("- a/vision: 1M context (assumed), "), "{differ}");
        assert!(differ.contains("sees pictures") && differ.contains("gets a/vision") && !differ.contains("b/x"), "{differ}");
        assert!(render(&[gone("b/x")], &m("a/lead")).unwrap().contains("agents run on a/lead"));
    }

    #[test]
    fn a_choice_stays_in_the_list() {
        let list = [listed("a/one", 128_000), listed("r/z-ai/glm", 128_000), gone("b/x")];
        let lead = m("a/lead");
        let model = |asked: Option<&str>| choose(&list, &lead, asked.map(m).as_ref()).map(|c| c.model.to_string());
        assert_eq!(model(None).unwrap(), "a/one", "the lead's model is not in the list");
        assert_eq!(choose(&list, &m("r/z-ai/glm"), None).unwrap().model, m("r/z-ai/glm"), "the lead's model is");
        assert_eq!(model(Some("A/One")).unwrap(), "a/one");
        assert_eq!(model(Some("z-ai/glm")).unwrap(), "r/z-ai/glm", "an id alone");
        let refused = model(Some("a/lead")).unwrap_err();
        assert!(refused.contains("a/lead is not one of") && refused.contains("- a/one: ") && refused.contains("- r/z-ai/glm: "), "{refused}");
        // Gone: the lead's model, and the lead is told.
        let c = choose(&list, &lead, Some(&m("b/x"))).unwrap();
        assert!(c.model == lead && c.note.as_ref().unwrap().contains("its provider was removed"), "{c:?}");
        let c = choose(&[gone("b/x")], &lead, None).unwrap();
        assert!(c.model == lead && c.note.is_some(), "{c:?}");
    }

    #[test]
    fn a_start_that_fills_half_of_a_model_goes_to_the_smallest_larger_one_it_fits() {
        let list = [listed("a/s", 128_000), listed("a/xl", 1_000_000), listed("a/m", 256_000)];
        let on = |start: u64| make_room(&list, Choice { model: m("a/s"), note: None }, start);
        assert_eq!(on(64_000), Choice { model: m("a/s"), note: None });
        let moved = on(70_000);
        assert!(moved.model == m("a/m") && moved.note.as_ref().unwrap().contains("instead of a/s: it starts with about 70k tokens"), "{moved:?}");
        assert_eq!(on(200_000).model, m("a/xl"));
        assert_eq!(on(900_000).model, m("a/xl"), "nothing fits it well: the largest");
        let same = [listed("a/s", 128_000), listed("a/t", 128_000)];
        assert_eq!(make_room(&same, Choice { model: m("a/s"), note: None }, 100_000).model, m("a/s"), "nowhere larger to go");
    }

    #[test]
    fn a_refusal_names_models_that_exist() {
        let priced = |r: &str, usd: f64| {
            let mut l = listed(r, 128_000);
            l.info.as_mut().unwrap().pricing.as_mut().unwrap().input_per_mtok = usd;
            l
        };
        let text = name_some(vec![priced("b/cheap", 0.1), priced("a/big", 2.0), gone("b/x"), priced("a/small", 0.3)], &m("a/big"));
        let at = |name: &str| text.find(name).unwrap_or_else(|| panic!("{name} in {text}"));
        assert!(at("- a/small") < at("- a/big") && at("- a/big") < at("- b/cheap") && !text.contains("b/x"), "{text}");
        let many = name_some((0..30).map(|i| priced(&format!("a/{i}"), 1.0)).collect(), &m("a/1"));
        assert!(many.lines().count() == 1 + MAX_NAMED + 1 && many.ends_with("(18 more)"), "{many}");
        assert_eq!(name_some(vec![gone("b/x")], &m("a/b")), "Omit model: the agent then runs on a/b.");
    }

    #[test]
    fn a_list_has_no_duplicates_and_an_end() {
        assert_eq!(clean(vec![m("a/b"), m("a/c"), m("a/b")]).unwrap(), [m("a/b"), m("a/c")]);
        assert!(clean((0..21).map(|i| m(&format!("a/{i}"))).collect()).is_err());
        assert_eq!((size(131_072), size(1_048_576), size(1_500_000)), ("131k".into(), "1M".into(), "1.5M".into()));
    }
}
