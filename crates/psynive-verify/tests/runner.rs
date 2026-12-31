use super::*;
use psynive_core::{CallRequest, ModelCallKind};

#[test]
fn suppression_rejects_mismatched_or_residual_direction_before_calling_the_model() {
    struct NoCalls;
    impl Llm for NoCalls {
        fn permit(&self, _: &CallRequest<'_>) -> bool {
            panic!("unsafe input reached permission check")
        }

        fn send(&self, _: &Model, _: &str, _: &[Value], _: Option<&str>) -> Call {
            panic!("unsafe input reached the model")
        }
    }

    let section = "\n## learning_direction\n\n```text\nprivate\n```\n";
    for (direction, input) in [
        (None, section.to_owned()),
        (Some("changed"), section.to_owned()),
        (Some("private"), section.repeat(2)),
    ] {
        let control = UndirectedMerge::new(direction.map(str::to_owned));
        let generator = Generator {
            llm: &NoCalls,
            model: &Model {
                id: "test".into(),
                effort: "medium".into(),
            },
            actual: Cell::default(),
            capture: None,
            control: Some(&control),
        };
        let request = ReflectionRequest {
            instructions: "Use the final ## learning_direction section.",
            input,
            response_schema: "{}",
            target_utterances: 0,
            open_beliefs: 2,
        };
        assert!(!generator.permit(&CallRequest {
            kind: ModelCallKind::Consolidation,
            partner_id: None,
            request: &request,
        }));
        assert!(control.failed.get());
        assert!(control.prepared.take().is_none());
    }
}
