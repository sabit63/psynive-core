use super::Handles;
use crate::json::{Object, proposal_json};
use crate::{BeliefId, Link, Operation, Proposal, ProposalId, ProposedScope, Stance, TraceId};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    beliefs: Vec<Object<NewBelief>>,
    links: Vec<Object<ExistingLink>>,
    archive: Vec<String>,
    values: Vec<Object<ValueLink>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewBelief {
    statement: String,
    evidence: Vec<Object<Evidence>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    replaces: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    message: String,
    stance: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValueLink {
    value: String,
    message: String,
    stance: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExistingLink {
    belief: String,
    message: String,
    stance: String,
}

/// An earlier utterance is linked only with a current one of the same stance on the same belief,
/// so a correction alone cannot establish a belief from earlier support.
fn recalled_alongside(links: &[Link], targets: &[TraceId]) -> std::result::Result<(), String> {
    for stance in [Stance::Support, Stance::Counter] {
        let (current, earlier): (Vec<&Link>, Vec<&Link>) = links
            .iter()
            .filter(|link| link.stance == stance)
            .partition(|link| targets.contains(&link.trace_id));
        if current.is_empty() && !earlier.is_empty() {
            return Err(format!(
                "earlier {stance:?} needs one from this conversation"
            ));
        }
    }
    Ok(())
}

pub(super) fn parse_proposal(
    text: &str,
    targets: &[TraceId],
    linked: &[(BeliefId, TraceId, Option<Stance>)],
    linked_values: &[(String, TraceId)],
    handles: &Handles,
    base_version: u64,
) -> std::result::Result<Proposal, String> {
    let json = proposal_json(text);
    let Object(response) =
        serde_json::from_str::<Object<Response>>(json).map_err(|e| e.to_string())?;
    let belief = |name: &str| {
        handles
            .beliefs
            .get(name)
            .copied()
            .ok_or_else(|| format!("unknown belief handle {name}"))
    };
    let link = |message: &str, stance: &str| {
        let trace_id = *handles
            .messages
            .get(message)
            .ok_or_else(|| format!("unknown message handle {message}"))?;
        let stance = match stance {
            "support" => Stance::Support,
            "counter" => Stance::Counter,
            _ => return Err(format!("unknown stance {stance}")),
        };
        Ok(Link { trace_id, stance })
    };
    let mut operations = Vec::new();
    for Object(item) in response.beliefs {
        let replaces = item.replaces.as_deref().map(belief).transpose()?;
        let evidence: Vec<Link> = item
            .evidence
            .into_iter()
            .map(|Object(e)| link(&e.message, &e.stance))
            .collect::<std::result::Result<_, _>>()?;
        if !evidence
            .iter()
            .any(|item: &Link| targets.contains(&item.trace_id) && item.stance == Stance::Support)
        {
            return Err("new belief needs support from this conversation".into());
        }
        recalled_alongside(&evidence, targets)?;
        operations.push(Operation::CreateBelief {
            scope: ProposedScope::Partner,
            statement: item.statement,
            replaces,
            links: evidence,
        });
    }

    let mut groups: Vec<(BeliefId, Vec<Link>, Vec<Link>)> = Vec::new();
    let mut positions = HashMap::new();
    for Object(item) in response.links {
        let id = belief(&item.belief)?;
        let link = link(&item.message, &item.stance)?;
        // A trace already counted for this belief is not counted again.
        if let Some((_, _, saved_stance)) = linked
            .iter()
            .find(|(belief_id, trace_id, _)| *belief_id == id && *trace_id == link.trace_id)
        {
            if targets.contains(&link.trace_id) && *saved_stance == Some(link.stance) {
                let index = *positions.entry(id).or_insert_with(|| {
                    groups.push((id, Vec::new(), Vec::new()));
                    groups.len() - 1
                });
                groups[index].2.push(link);
            }
            continue;
        }
        let index = *positions.entry(id).or_insert_with(|| {
            groups.push((id, Vec::new(), Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(link);
    }
    for (_, links, dropped_targets) in &groups {
        let recalled_links: Vec<_> = links.iter().chain(dropped_targets).copied().collect();
        recalled_alongside(&recalled_links, targets)?;
    }
    operations.extend(
        groups
            .into_iter()
            .filter(|(_, links, _)| !links.is_empty())
            .map(|(belief_id, links, _)| Operation::LinkBelief { belief_id, links }),
    );
    let mut archived = HashSet::new();
    for id in response.archive {
        let belief_id = belief(&id)?;
        if !archived.insert(belief_id) {
            return Err(format!("belief {id} is repeated in archive"));
        }
        operations.push(Operation::ArchiveBelief { belief_id });
    }
    let mut value_groups: Vec<(String, Vec<Link>)> = Vec::new();
    let mut submitted_values = HashSet::new();
    for Object(item) in response.values {
        let value = handles
            .values
            .get(&item.value)
            .ok_or_else(|| format!("unknown value handle {}", item.value))?;
        let evidence = link(&item.message, &item.stance)?;
        if !targets.contains(&evidence.trace_id) {
            return Err(format!("message {} is not a target", item.message));
        }
        let pair = (value.clone(), evidence.trace_id);
        let duplicate = !submitted_values.insert(pair.clone());
        if !duplicate && linked_values.contains(&pair) {
            continue;
        }
        if let Some((_, links)) = value_groups.iter_mut().find(|(id, _)| id == value) {
            links.push(evidence);
        } else {
            value_groups.push((value.clone(), vec![evidence]));
        }
    }
    operations.extend(
        value_groups
            .into_iter()
            .map(|(value_id, links)| Operation::LinkValue { value_id, links }),
    );
    Ok(Proposal {
        id: ProposalId::new(),
        base_version,
        reviewed_trace_ids: targets.to_vec(),
        read_inputs: Vec::new(),
        operations,
    })
}
