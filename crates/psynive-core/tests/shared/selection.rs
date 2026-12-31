use super::*;
use crate::tests::semantic::{FakeEmbedder, vectorize};

mod directory;

fn setup(seed: &Seed) -> (tempfile::TempDir, SharedPersona) {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(seed).unwrap();
    (dir, sdk)
}

fn input(session: &str) -> TurnContextInput {
    TurnContextInput {
        partner_id: "alice".into(),
        session_id: session.into(),
        query: "Beacon".into(),
        belief_budget: None,
        min_similarity: None,
        preferred_directory: None,
        lexical_filter: None,
    }
}

fn ids(messages: &[Message]) -> Vec<InputId> {
    messages.iter().map(|m| m.input_id).collect()
}

const FULL_COVERAGE: LexicalFilter = LexicalFilter {
    min_coverage: 1.0,
    max_prevalence: 1.0,
};

#[test]
fn lexical_filter_is_validated_even_without_a_query_or_scopes() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    for query in ["", "Beacon"] {
        let mut turn = input("now");
        turn.query = query.into();
        let mut search = SearchBackgroundsInput {
            partner_id: "alice",
            query,
            ..Default::default()
        };
        for value in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
            for (field, filter) in [
                (
                    "min_coverage",
                    LexicalFilter {
                        min_coverage: value,
                        ..FULL_COVERAGE
                    },
                ),
                (
                    "max_prevalence",
                    LexicalFilter {
                        max_prevalence: value,
                        ..FULL_COVERAGE
                    },
                ),
            ] {
                turn.lexical_filter = Some(filter);
                search.lexical_filter = Some(filter);
                assert!(matches!(
                    sdk.prepare_turn_context(&turn, c),
                    Err(Error::Invalid(name)) if name == field
                ));
                assert!(matches!(
                    sdk.search_backgrounds(&search, None, c),
                    Err(Error::Invalid(name)) if name == field
                ));
            }
        }
        for value in [0.0, 1.0] {
            let filter = LexicalFilter {
                min_coverage: value,
                max_prevalence: value,
            };
            turn.lexical_filter = Some(filter);
            search.lexical_filter = Some(filter);
            sdk.prepare_turn_context(&turn, c).unwrap();
            sdk.search_backgrounds(&search, None, c).unwrap();
        }
    }
}

#[test]
fn lexical_filter_restores_only_the_committed_reply_and_its_attribution() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let query = "Beacon orchard compass";
    let (strong, reply) = sdk
        .commit_turn(
            "alice",
            "old",
            message(query),
            TurnMessage {
                text: "Host response",
                ..REPLY
            },
            NotSupplied,
            c,
        )
        .unwrap();
    // Both originals fall between the matched utterance and its committed reply.
    let (weak, _) = save(&sdk, "old", 124, "Beacon", "Another reply");
    save(&sdk, "now", 500, query, "Current reply");
    for text in [query, "Beacon"] {
        sdk.record_background(&BeliefScope::Global, text, None, None, c)
            .unwrap();
    }
    let prepare = |lexical_filter, included: &[InputId]| {
        let turn = TurnContextInput {
            query: query.into(),
            lexical_filter,
            ..input("now")
        };
        let (context, ()) = sdk
            .prepare_turn_context_with_selection(&turn, c, |_| SharedTurnSelection {
                earlier: EarlierSelection {
                    included: included.iter().copied().collect(),
                    output: (),
                },
                belief_budget: 0,
                belief_len: |_: &ContextBelief| 0,
            })
            .unwrap();
        let search = SearchBackgroundsInput {
            partner_id: "alice",
            query,
            lexical_filter,
            ..Default::default()
        };
        assert_eq!(
            context.background,
            sdk.search_backgrounds(&search, None, c).unwrap().items
        );
        context
    };
    let unfiltered = prepare(None, &[]);
    assert_eq!(unfiltered.background.len(), 2);
    assert!(ids(&unfiltered.memories).contains(&weak));

    let filter = Some(FULL_COVERAGE);
    let filtered = prepare(filter, &[]);
    assert_eq!(filtered.earlier_deduped_memories, 0);
    assert_eq!(filtered.background.len(), 1);
    assert_eq!(filtered.background[0].text, query);
    assert_eq!(ids(&filtered.memories), [strong, reply]);
    assert_eq!(filtered.host_replies, HashSet::from([reply]));
    // Make the host reply the preceding message of an earlier candidate.
    save(&sdk, "old", 470, "Next question", "Next reply");
    let kept = prepare(filter, &[reply]);
    assert_eq!(ids(&kept.earlier), [reply]);
    assert_eq!(ids(&kept.memories), [strong]);
    assert_eq!(kept.host_replies, HashSet::from([reply]));
    assert_eq!(kept.earlier_deduped_memories, 0);
    let quoted = prepare(filter, &[strong]);
    assert_eq!(ids(&quoted.earlier), [strong]);
    assert!(quoted.memories.is_empty());
    assert_eq!(quoted.earlier_deduped_memories, 1);

    sdk.0.forget_execute("alice", &[reply], c).unwrap();
    let forgotten = prepare(filter, &[]);
    assert_eq!(ids(&forgotten.memories), [strong]);
    assert!(forgotten.host_replies.is_empty());
}

#[test]
fn semantic_utterance_hit_restores_its_reply_at_the_similarity_floor() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let (utterance, reply) = save(&sdk, "old", 1, "住まい", "Understood");
    let fake = FakeEmbedder::new();
    vectorize(&sdk.0, "alice", &fake);
    let prepare = |lexical_filter, min_similarity| {
        let turn = TurnContextInput {
            query: "引っ越し".into(),
            lexical_filter,
            min_similarity,
            ..input("now")
        };
        let (ctx, ()) = sdk
            .0
            .prepare_turn_context_with_selection(&turn, Some(&all_materials(&fake)), c, |_| {
                EarlierSelection::all(&[])
            })
            .unwrap();
        assert!(ctx.host_replies.is_empty());
        ids(&ctx.memories)
    };
    assert_eq!(prepare(Some(FULL_COVERAGE), None), [utterance, reply]);
    assert!(prepare(Some(FULL_COVERAGE), Some(0.95)).is_empty());
}

#[test]
fn lexical_filter_keeps_pairs_atomic_even_when_both_sides_match() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let pairs = [1, 3, 5].map(|at| save(&sdk, "old", at, "Beacon question", "Beacon"));
    let prepare = |lexical_filter| {
        let turn = TurnContextInput {
            lexical_filter,
            ..input("now")
        };
        let (ctx, ()) = sdk
            .0
            .prepare_turn_context_with_selection(&turn, None, c, |_| EarlierSelection::all(&[]))
            .unwrap();
        ids(&ctx.memories)
    };
    let ranked = sdk
        .search_memories(
            &SearchMemoriesInput {
                partner_id: "alice".into(),
                query: "Beacon".into(),
                limit: Some(5),
                ..Default::default()
            },
            c,
        )
        .unwrap();
    assert_eq!(ranked.items.len(), 5);
    assert_eq!(
        prepare(None),
        ranked
            .items
            .iter()
            .map(|item| item.input_id)
            .collect::<Vec<_>>()
    );
    let matched = prepare(Some(FULL_COVERAGE));
    assert_eq!(matched.len(), 4);
    assert_eq!(matched.iter().collect::<HashSet<_>>().len(), 4);
    for &[utterance, reply] in matched.as_chunks::<2>().0 {
        assert!(pairs.contains(&(utterance, reply)));
    }
    let (_, single) = save(&sdk, "old", 7, "Unrelated", "Beacon");
    let matched = prepare(Some(FULL_COVERAGE));
    assert_eq!(matched.len(), 5);
    assert!(matched.contains(&single));
}

#[test]
fn selective_topic_matches_survive_as_the_document_count_grows() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    for n in 0..20 {
        sdk.record_background(&BeliefScope::Global, &format!("Manual {n}"), None, None, c)
            .unwrap();
    }
    let mut turn = input("now");
    turn.lexical_filter = Some(LexicalFilter {
        min_coverage: 1.0,
        max_prevalence: 1.0 / 3.0,
    });
    let search = SearchBackgroundsInput {
        partner_id: "alice",
        query: &turn.query,
        lexical_filter: turn.lexical_filter,
        ..Default::default()
    };
    for n in 1..=10 {
        sdk.record_background(&BeliefScope::Global, &format!("Beacon {n}"), None, None, c)
            .unwrap();
        let hits = sdk.search_backgrounds(&search, None, c).unwrap().items;
        assert_eq!(hits.len(), n.min(5), "topic documents = {n}");
        assert_eq!(hits, sdk.prepare_turn_context(&turn, c).unwrap().background);
    }
    let common = SearchBackgroundsInput {
        query: "Manual",
        ..search
    };
    assert!(
        sdk.search_backgrounds(&common, None, c)
            .unwrap()
            .items
            .is_empty()
    );
}

#[test]
fn lexical_filter_keeps_direct_semantic_matches_before_the_background_limit() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let fake = FakeEmbedder::new();
    let mut embedding = all_materials(&fake);
    // The store maps cosine to [0, 1], giving the partial hit 0.5 and the others about 0.9.
    let weak = sdk
        .record_background(
            &BeliefScope::Global,
            "Beacon orchard compass",
            None,
            None,
            c,
        )
        .unwrap();
    for n in 0..6 {
        sdk.record_background(&BeliefScope::Global, &format!("住まい {n}"), None, None, c)
            .unwrap();
    }
    vectorize(&sdk.0, "alice", &fake);
    // Keep 引っ越し in-vocabulary (df >= 1) without adding a semantic hit so
    // the partial match `weak` covers 3/4 known query terms instead of 3/3.
    sdk.record_background(&BeliefScope::Global, "引っ越し", None, None, c)
        .unwrap();
    let mut request = SearchBackgroundsInput {
        partner_id: "alice",
        query: "Beacon orchard compass 引っ越し",
        ..Default::default()
    };
    let search = |request: &SearchBackgroundsInput<'_>, embedding: &Embedding<'_>| {
        let items = sdk
            .search_backgrounds(request, Some(embedding), c)
            .unwrap()
            .items;
        let turn = TurnContextInput {
            query: request.query.into(),
            min_similarity: request.min_similarity,
            lexical_filter: request.lexical_filter,
            ..input("now")
        };
        assert_eq!(
            items,
            sdk.0
                .prepare_turn_context(&turn, Some(embedding), c)
                .unwrap()
                .background
        );
        items
    };
    let original = search(&request, &embedding);
    assert_eq!(original.len(), 5);
    assert!(original.iter().any(|b| b.input_id == weak));
    request.lexical_filter = Some(FULL_COVERAGE);
    let filtered = search(&request, &embedding);
    assert_eq!(filtered.len(), 5);
    assert!(filtered.iter().all(|b| b.text.starts_with("住まい")));

    embedding.min_similarity = Some(0.95);
    assert!(search(&request, &embedding).is_empty());
    request.min_similarity = Some(0.85);
    assert_eq!(search(&request, &embedding), filtered);
    request.min_similarity = Some(0.5);
    assert!(
        search(&request, &embedding)
            .iter()
            .any(|b| b.input_id == weak)
    );
    embedding.materials.background = false;
    assert!(search(&request, &embedding).is_empty());
}

#[test]
fn background_search_uses_only_permitted_vectors_and_respects_cache_policy() {
    let dir = tempdir().unwrap();
    let host = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), host.clone()).unwrap();
    // No seed or partner exists. Building turn context would require a seed.
    let c = &Cancel::new();
    let doc = NewBackground {
        scope: BeliefScope::Global,
        text: "引っ越し".into(),
        occurred_at: None,
    };
    let id = sdk.record_backgrounds(&[doc], c).unwrap()[0];
    let (scope, _) = sdk
        .scope_bindings(c)
        .unwrap()
        .into_iter()
        .find(|(_, purpose)| matches!(purpose, ScopePurpose::Background(BeliefScope::Global)))
        .unwrap();
    let fake = FakeEmbedder::new();
    host.run_vector_step(&[scope], &fake, &|_, _| true, &Default::default(), c)
        .unwrap();

    let host_records = || {
        let scopes = host.list_scopes(c).unwrap();
        let input = memnive_core::FindInput {
            scope_ids: scopes.iter().map(|s| s.id).collect(),
            ..Default::default()
        };
        (scopes, host.find(&input, c).unwrap().hits)
    };
    let before = host_records();
    let changes = sdk.0.db.total_changes();
    let mut request = SearchBackgroundsInput {
        partner_id: "alice",
        query: "住まい",
        ..Default::default()
    };
    let mut embedding = all_materials(&fake);
    embedding.materials.background = false;
    for option in [None, Some(&embedding)] {
        let result = sdk.search_backgrounds(&request, option, c).unwrap();
        assert!(result.items.is_empty());
        assert_eq!(result.semantic, SemanticSearch::NotRequested);
    }

    embedding.materials.background = true;
    for (cache, expected) in [
        (false, SemanticSearch::Used),
        (true, SemanticSearch::Used),
        (true, SemanticSearch::Cached),
        (false, SemanticSearch::Used),
        (true, SemanticSearch::Cached),
    ] {
        request.query_vector_cache = cache;
        let result = sdk
            .search_backgrounds(&request, Some(&embedding), c)
            .unwrap();
        assert_eq!(result.items[0].input_id, id);
        assert_eq!(result.semantic, expected);
    }
    embedding.min_similarity = Some(0.95);
    let strict = sdk
        .search_backgrounds(&request, Some(&embedding), c)
        .unwrap();
    assert!(strict.items.is_empty());
    request.min_similarity = Some(0.7);
    let relaxed = sdk
        .search_backgrounds(&request, Some(&embedding), c)
        .unwrap();
    assert_eq!(relaxed.items[0].input_id, id);
    assert_eq!(sdk.0.db.total_changes(), changes);
    assert_eq!(host_records(), before);
}

#[test]
fn background_search_matches_the_context_limit_and_partner_scope() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let mut request = SearchBackgroundsInput {
        partner_id: "alice",
        query: "Beacon",
        ..Default::default()
    };
    save(&sdk, "old", 1, "Beacon", "Reply");
    sdk.record_note("alice", "Beacon", 2, c).unwrap();
    sdk.record_background(&BeliefScope::Partner("bob".into()), "Beacon", None, None, c)
        .unwrap();
    let fake = FakeEmbedder::new();
    let empty = sdk
        .search_backgrounds(&request, Some(&all_materials(&fake)), c)
        .unwrap();
    assert!(empty.items.is_empty());
    assert_eq!(empty.semantic, SemanticSearch::NotRequested);

    for n in 0..7 {
        let scope = if n % 2 == 0 {
            BeliefScope::Global
        } else {
            BeliefScope::Partner("alice".into())
        };
        sdk.record_background(&scope, &format!("Beacon {n}"), None, None, c)
            .unwrap();
    }
    let hits = sdk.search_backgrounds(&request, None, c).unwrap();
    assert_eq!(hits.items.len(), 5);
    assert_eq!(
        hits.items,
        sdk.prepare_turn_context(&input("now"), c)
            .unwrap()
            .background
    );
    request.query = "  ";
    let blank = sdk
        .search_backgrounds(&request, Some(&all_materials(&fake)), c)
        .unwrap();
    assert!(blank.items.is_empty());
    assert_eq!(blank.semantic, SemanticSearch::NotRequested);
}

#[test]
fn shared_background_keeps_lexical_hits_on_embedding_failure() {
    struct Failing(ApiErrorKind);

    impl Embedder for Failing {
        fn target(&self) -> VectorTarget {
            FakeEmbedder::new().target()
        }

        fn embed(&self, _: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
            Err(self.0.into())
        }
    }

    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let id = sdk
        .record_background(&BeliefScope::Global, "Beacon manual", None, None, c)
        .unwrap();
    let request = SearchBackgroundsInput {
        partner_id: "alice",
        query: "Beacon",
        ..Default::default()
    };
    for kind in [ApiErrorKind::Connection, ApiErrorKind::Timeout] {
        let result = sdk
            .search_backgrounds(&request, Some(&all_materials(&Failing(kind))), c)
            .unwrap();
        assert_eq!(result.items[0].input_id, id);
        assert_eq!(result.semantic, SemanticSearch::Failed(kind.into()));
    }
    assert!(matches!(
        sdk.search_backgrounds(
            &request,
            Some(&all_materials(&Failing(ApiErrorKind::Cancelled))),
            c
        ),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    c.cancel();
    assert!(matches!(
        sdk.search_backgrounds(&request, None, c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
}

#[test]
fn current_session_is_excluded_before_search_and_evidence_limits() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    // Both early hits will fall outside the standalone recent window.
    let first = save(&sdk, "now", 1, "Beacon", "Beacon");
    let others = [1, 2, 3].map(|day| {
        save(
            &sdk,
            &format!("other{day}"),
            day * 86_400_000,
            "Beacon question",
            "Beacon reply",
        )
    });
    save(&sdk, "now", 400_000_000, "Beacon", "Beacon");
    let traces: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .iter()
        .map(|t| t.trace_id)
        .collect();
    let belief = apply(
        &sdk.0,
        &traces,
        vec![create(ProposedScope::Partner, "Check the beacon.", &traces)],
    )[0];
    for n in 1..=12 {
        save(&sdk, "now", 400_000_000 + n * 10, "continue", "ok");
    }
    let ctx = sdk.prepare_turn_context(&input("now"), c).unwrap();
    assert!(ctx.recent.is_empty());
    assert_eq!(
        ids(&ctx.earlier),
        others.map(|(u, r)| [u, r]).as_flattened()
    );
    assert!(ctx.memories.is_empty());
    assert_eq!(ctx.beliefs[1].id, belief);
    assert!(ctx.beliefs[1].said.is_empty());
    let (selected, ()) = sdk
        .prepare_turn_context_with_selection(&input("now"), c, |draft| {
            assert_eq!(draft.earlier_deduped_memories, 0);
            assert!(draft.recent.is_empty());
            assert_eq!(draft.earlier, ctx.earlier);
            SharedTurnSelection {
                earlier: EarlierSelection::all(&[]),
                belief_budget: 1,
                belief_len: move |b: &ContextBelief| {
                    assert_eq!(ids(&b.said), others.map(|pair| pair.0));
                    1
                },
            }
        })
        .unwrap();
    assert!(selected.earlier.is_empty());
    assert_eq!(selected.memories.len(), 5);
    assert!(
        selected
            .memories
            .iter()
            .all(|m| others.iter().any(|&(u, r)| [u, r].contains(&m.input_id)))
    );
    assert_eq!(selected.beliefs[1].id, belief);
    assert_eq!(ids(&selected.beliefs[1].said), others.map(|pair| pair.0));

    let other = sdk.prepare_turn_context(&input("other1"), c).unwrap();
    let other_ids = ids(&other.earlier);
    assert_eq!(&other_ids[..2], &[first.0, first.1]);
    assert_eq!(
        &other_ids[2..6],
        &[others[1].0, others[1].1, others[2].0, others[2].1]
    );
    assert!(!other_ids.contains(&others[0].0) && !other_ids.contains(&others[0].1));
}

#[test]
fn shared_search_looks_past_current_session_hits() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let old_text = format!("Beacon {}", "unrelated details ".repeat(200));
    let old = save(&sdk, "old", 2, &old_text, "Noted");
    let mut now = vec![save(&sdk, "now", 1, "continue", "ok")];
    now.extend((1..=11).map(|n| save(&sdk, "now", 400_000_000 + n * 10, "Beacon", "Beacon")));

    let (ctx, ()) = sdk
        .prepare_turn_context_with_selection(&input("now"), c, |draft| {
            assert_eq!(ids(&draft.earlier), [old.0, old.1]);
            SharedTurnSelection {
                earlier: EarlierSelection::all(&[]),
                belief_budget: 0,
                belief_len: |_: &ContextBelief| 0,
            }
        })
        .unwrap();
    assert!(ctx.memories.iter().any(|message| message.input_id == old.0));
    let now_ids: Vec<_> = now
        .iter()
        .flat_map(|&(user, reply)| [user, reply])
        .collect();
    assert!(
        ctx.memories
            .iter()
            .all(|message| !now_ids.contains(&message.input_id))
    );
}

#[test]
fn selection_sees_fixed_material_and_measures_only_unselected_evidence() {
    let seed = Seed {
        revisable_beliefs: vec!["Check first.".into()],
        ..detailed_seed()
    };
    let (_dir, sdk) = setup(&seed);
    let c = &Cancel::new();
    let note = sdk.record_note("alice", "Remember this.", 1, c).unwrap();
    let long = format!("Beacon {}", "🍵".repeat(500));
    let first = save(&sdk, "before", 2, &long, "Beacon reply");
    let second = save(&sdk, "before", 4, "Beacon kept", "ok");
    let rule = sdk.0.list_beliefs("alice").unwrap()[1].id;
    let traces: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .iter()
        .map(|t| t.trace_id)
        .collect();
    apply(&sdk.0, &traces, vec![link(rule, &traces, Stance::Support)]);
    let default = sdk.prepare_turn_context(&input("new"), c).unwrap();
    assert!(default.beliefs[1].said.is_empty());
    assert_eq!(
        ids(&default.earlier),
        [first.0, first.1, second.0, second.1]
    );
    assert!(!sdk.0.session_exists("alice", "new").unwrap());

    let note_len = default.notes[0].text.encode_utf16().count();
    let quoted_len = 2;
    let exact = note_len + seed.revisable_beliefs[0].encode_utf16().count() + quoted_len;
    for limit in [note_len, exact - 1, exact] {
        let (ctx, output) = sdk
            .prepare_turn_context_with_selection(&input("new"), c, |draft| {
                assert_eq!(draft.profile, seed.profile);
                assert_eq!(draft.traits, default.traits);
                assert_eq!(draft.values, default.values);
                assert_eq!(draft.voice, seed.voice);
                assert_eq!(draft.beliefs, default.beliefs[..1]);
                assert!(draft.has_belief_candidates);
                assert_eq!(ids(&draft.notes), [note]);
                assert_eq!(draft.earlier, default.earlier);
                let kept = &draft.earlier[2..];
                SharedTurnSelection {
                    earlier: EarlierSelection {
                        included: ids(kept).into_iter().collect(),
                        output: kept[0].text.clone(),
                    },
                    belief_budget: limit - draft.notes[0].text.encode_utf16().count(),
                    belief_len: move |b: &ContextBelief| {
                        assert_eq!(b.id, rule);
                        assert_eq!(ids(&b.said), [first.0]);
                        b.statement.encode_utf16().count()
                            + b.said[0].text.encode_utf16().take(quoted_len).count()
                    },
                }
            })
            .unwrap();
        assert_eq!(output, "Beacon kept");
        assert!(ctx.has_belief_candidates);
        assert_eq!(ids(&ctx.earlier), [second.0, second.1]);
        assert_eq!(
            ids(&ctx.memories).into_iter().collect::<HashSet<_>>(),
            HashSet::from([first.0, first.1])
        );
        assert_eq!(ctx.beliefs[0], default.beliefs[0]);
        if limit == exact {
            assert_eq!(ctx.beliefs[1].said[0].text, long);
            assert!(ctx.omitted.is_empty());
        } else {
            assert_eq!(ctx.beliefs.len(), 1);
            assert_eq!(ctx.omitted, [rule]);
        }
    }
    assert!(!sdk.0.session_exists("alice", "new").unwrap());
}

#[test]
fn exception_is_measured_with_its_rule_but_can_survive_alone() {
    use crate::tests::consolidation::{
        add,
        exception::{broad, make_exception},
    };
    let (_dir, sdk) = setup(&seed());
    let (original, rule) = broad(&sdk.0);
    let exception = make_exception(&sdk.0, original);
    // The most recently supported rule must still wait for its exception to fit.
    add(&sdk.0, "alice", rule, Stance::Support);
    let request = TurnContextInput {
        partner_id: "visitor".into(),
        ..input("new")
    };
    let c = &Cancel::new();
    for limit in [1, 2, 3] {
        let (ctx, ()) = sdk
            .prepare_turn_context_with_selection(&request, c, |draft| {
                assert!(draft.earlier.is_empty());
                assert!(draft.has_belief_candidates);
                SharedTurnSelection {
                    earlier: EarlierSelection::all(&draft.earlier),
                    belief_budget: limit,
                    belief_len: move |b: &ContextBelief| {
                        if b.id == rule {
                            1
                        } else {
                            assert_eq!(b.id, exception);
                            assert_eq!(b.exception_of, Some(rule));
                            2
                        }
                    },
                }
            })
            .unwrap();
        assert!(ctx.has_belief_candidates);
        match limit {
            1 => assert_eq!(ctx.omitted, [rule, exception]),
            2 => {
                assert_eq!(ctx.omitted, [rule]);
                assert_eq!(ctx.beliefs[1].id, exception);
                assert_eq!(ctx.beliefs[1].exception_of, None);
            }
            _ => {
                assert!(ctx.omitted.is_empty());
                assert_eq!(ctx.beliefs[2].exception_of, Some(rule));
            }
        }
    }
    assert!(sdk.0.scope("visitor").unwrap().is_none());
}

#[test]
fn only_selection_rejects_an_input_budget() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let request = TurnContextInput {
        belief_budget: Some(0),
        ..input("new")
    };
    assert!(matches!(
        sdk.prepare_turn_context_with_selection::<(), fn(&ContextBelief) -> usize>(
            &request,
            c,
            |_| panic!("invalid input")
        ),
        Err(Error::Invalid("belief_budget"))
    ));
    assert_eq!(
        sdk.prepare_turn_context(&request, c).unwrap().beliefs.len(),
        1
    );
    assert!(sdk.list_partners(c).unwrap().is_empty());
}

#[test]
fn host_replies_follow_earlier_selection_and_memory_matches() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let (_, host) = sdk
        .commit_turn("alice", "old", message("Beacon"), REPLY, NotSupplied, c)
        .unwrap();
    let supplied = save(&sdk, "old", 500, "Beacon question", "Beacon answer");
    for (keep, query) in [(true, ""), (false, "Beacon"), (false, "")] {
        let request = TurnContextInput {
            query: query.into(),
            ..input("new")
        };
        let (ctx, ()) = sdk
            .prepare_turn_context_with_selection(&request, c, |draft| {
                assert_eq!(draft.host_replies, HashSet::from([host]));
                assert!(ids(&draft.earlier).contains(&supplied.1));
                SharedTurnSelection {
                    earlier: EarlierSelection {
                        included: if keep {
                            ids(&draft.earlier).into_iter().collect()
                        } else {
                            HashSet::new()
                        },
                        output: (),
                    },
                    belief_budget: 0,
                    belief_len: |_: &ContextBelief| 0,
                }
            })
            .unwrap();
        assert_eq!(ids(&ctx.earlier).contains(&host), keep);
        if query.is_empty() {
            assert!(ctx.memories.is_empty());
        } else {
            assert!(ids(&ctx.memories).contains(&host));
            assert!(ids(&ctx.memories).contains(&supplied.1));
        }
        assert_eq!(
            ctx.host_replies,
            if keep || !query.is_empty() {
                HashSet::from([host])
            } else {
                HashSet::new()
            }
        );
    }
}

#[test]
fn interleaved_sessions_keep_only_complete_pairs_and_merge_host_replies() {
    use std::collections::HashMap;

    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let (a, ra) = sdk
        .commit_turn("alice", "a", message("First"), REPLY, NotSupplied, c)
        .unwrap();
    let (b, rb) = sdk
        .commit_turn(
            "alice",
            "b",
            TurnMessage {
                text: "Second",
                occurred_at: 200,
                dedupe_key: Some("user-b"),
            },
            TurnMessage {
                text: "Beacon second",
                occurred_at: 500,
                dedupe_key: Some("reply-b"),
            },
            NotSupplied,
            c,
        )
        .unwrap();
    for partial in [b, rb] {
        let (ctx, ()) = sdk
            .prepare_turn_context_with_selection(&input("new"), c, |draft| {
                assert_eq!(ids(&draft.earlier), [a, b, ra, rb]);
                assert_eq!(draft.earlier_pairs, HashMap::from([(ra, a), (rb, b)]));
                assert_eq!(draft.host_replies, HashSet::from([ra, rb]));
                SharedTurnSelection {
                    earlier: EarlierSelection {
                        included: HashSet::from([a, ra, partial]),
                        output: (),
                    },
                    belief_budget: 0,
                    belief_len: |_: &ContextBelief| 0,
                }
            })
            .unwrap();
        assert_eq!(ctx.earlier_pairs, HashMap::from([(ra, a)]));
        assert_eq!(ids(&ctx.memories).contains(&rb), partial == b);
        assert!(!ids(&ctx.memories).contains(&ra));
        assert_eq!(ctx.host_replies, HashSet::from([ra, rb]));
    }
}

#[test]
fn previous_candidates_require_a_supplied_turn_in_this_session() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let request = input("now");
    save(&sdk, "other", 10, "Old", "Reply");
    sdk.commit_turn("bob", "now", message("Bob"), REPLY, Supplied, c)
        .unwrap();
    for saved in [false, true] {
        if saved {
            sdk.commit_turn("alice", "now", message("Alice"), REPLY, NotSupplied, c)
                .unwrap();
        }
        let (ctx, ()) = sdk
            .prepare_turn_context_with_selection(&request, c, |draft| {
                assert!(draft.previously_available_earlier.is_none());
                assert!(!draft.has_belief_candidates);
                assert_eq!(draft.beliefs.len(), 1);
                SharedTurnSelection {
                    earlier: EarlierSelection::all(&draft.earlier),
                    belief_budget: 0,
                    belief_len: |_: &ContextBelief| 0,
                }
            })
            .unwrap();
        assert!(ctx.previously_available_earlier.is_none());
        assert!(!ctx.has_belief_candidates);
    }
}

#[test]
fn previous_candidates_follow_selection_and_exclude_overlapping_and_later_turns() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let request = input("now");
    let old = save(&sdk, "other", 10, "Old", "Reply");
    // Place the boundary strictly after the old memory save without sleeping.
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 1000;
    assert_eq!(
        ids(&sdk.prepare_turn_context(&request, c).unwrap().earlier),
        [old.0, old.1]
    );
    // Started earlier, but the reply came while the supplied turn was running.
    let overlap = sdk
        .commit_turn(
            "alice",
            "parallel",
            TurnMessage {
                occurred_at: 20,
                ..message("Parallel")
            },
            TurnMessage {
                occurred_at: start + 1,
                ..REPLY
            },
            NotSupplied,
            c,
        )
        .unwrap();
    save(&sdk, "now", start, "Current", "Done");
    // A later commit can have old timestamps on both messages.
    let late = save(&sdk, "other", 30, "Late", "Reply");
    let expected = HashSet::from([old.0, old.1]);
    let all = sdk.prepare_turn_context(&request, c).unwrap();
    assert_eq!(all.previously_available_earlier.as_ref(), Some(&expected));
    let (ctx, ()) = sdk
        .prepare_turn_context_with_selection(&request, c, |draft| {
            assert_eq!(draft.previously_available_earlier.as_ref(), Some(&expected));
            assert_eq!(
                ids(&draft.earlier).into_iter().collect::<HashSet<_>>(),
                HashSet::from([old.0, old.1, overlap.0, overlap.1, late.0, late.1])
            );
            SharedTurnSelection {
                earlier: EarlierSelection {
                    included: HashSet::from([old.1, late.0, late.1]),
                    output: (),
                },
                belief_budget: 0,
                belief_len: |_: &ContextBelief| 0,
            }
        })
        .unwrap();
    assert_eq!(
        ctx.previously_available_earlier,
        Some(HashSet::from([old.1]))
    );
}

#[test]
fn delayed_save_during_a_supplied_turn_is_new_even_with_old_message_times() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let request = input("now");
    assert!(
        sdk.prepare_turn_context(&request, c)
            .unwrap()
            .earlier
            .is_empty()
    );
    let delayed = save(&sdk, "parallel", 10, "Delayed", "Reply");
    let current = save(&sdk, "now", 20, "Current", "Done");
    let ctx = sdk.prepare_turn_context(&request, c).unwrap();
    assert_eq!(ids(&ctx.earlier), [delayed.0, delayed.1]);
    assert_eq!(ctx.previously_available_earlier, Some(HashSet::new()));

    let pair = [current.0, current.1];
    let preview = sdk.forget_preview("alice", &pair, c).unwrap();
    sdk.forget_execute_checked("alice", &pair, &preview.check, c)
        .unwrap();
    let ctx = sdk.prepare_turn_context(&request, c).unwrap();
    assert!(ctx.previously_available_earlier.is_none());
}

#[test]
fn parallel_turn_becomes_previous_only_after_the_next_supplied_turn() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let request = input("now");
    save(&sdk, "now", 10, "Start", "Done");
    let parallel = save(&sdk, "other", 20, "Parallel", "Reply");
    let ctx = sdk.prepare_turn_context(&request, c).unwrap();
    assert_eq!(ids(&ctx.earlier), [parallel.0, parallel.1]);
    assert_eq!(ctx.previously_available_earlier, Some(HashSet::new()));

    // Make the supplied turn start strictly after the parallel memory save.
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 1000;
    save(&sdk, "now", start, "Continue", "Done");
    let expected = HashSet::from([parallel.0, parallel.1]);
    sdk.prepare_turn_context_with_selection(&request, c, |draft| {
        assert_eq!(ids(&draft.earlier), [parallel.0, parallel.1]);
        assert_eq!(draft.previously_available_earlier.as_ref(), Some(&expected));
        SharedTurnSelection {
            earlier: EarlierSelection {
                included: expected,
                output: (),
            },
            belief_budget: 0,
            belief_len: |_: &ContextBelief| 0,
        }
    })
    .unwrap();
}

#[test]
fn current_session_does_not_use_an_earlier_session_slot() {
    let (_dir, sdk) = setup(&seed());
    save(&sdk, "now", 10, "Start", "Done");
    let first = save(&sdk, "a", 20, "First", "Reply");
    let second = save(&sdk, "b", 30, "Second", "Reply");
    let third = save(&sdk, "c", 40, "Third", "Reply");
    save(&sdk, "now", 50, "Continue", "Done");
    let last = save(&sdk, "a", 60, "Last", "Reply");
    let ctx = sdk
        .prepare_turn_context(&input("now"), &Cancel::new())
        .unwrap();
    assert_eq!(
        ids(&ctx.earlier),
        [
            first.0, first.1, second.0, second.1, third.0, third.1, last.0, last.1
        ]
    );
}
