//! `ask_user` tool: ask the user a question, optionally with choices, and return their answer.
//!
//! The question travels as a permission request: the daemon always asks for this tool (in every
//! mode, `auto` included) and the client sends the user's answer back as the note of the
//! approval, which arrives here as [`ToolCtx::user_note`]. An approval without a note is not an
//! answer (a bare "allow", a headless `--auto` run, a client that cannot type one): the tool then
//! reports that no answer came, so the model never mistakes it for a choice.

use crate::args::{normalize_args, parse_args};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

pub struct AskUserTool;

#[derive(Deserialize)]
struct AskArgs {
    question: String,
    #[serde(default)]
    options: Option<Vec<String>>,
    #[serde(default)]
    allow_custom: Option<bool>,
}

const ALIASES: &[(&str, &str)] = &[
    ("prompt", "question"),
    ("query", "question"),
    ("choices", "options"),
    ("answers", "options"),
];

const MAX_QUESTION_CHARS: usize = 2000;
const MAX_OPTIONS: usize = 10;
const MAX_OPTION_CHARS: usize = 200;
/// The answer handed back to the model is cut to this many characters.
const MAX_ANSWER_CHARS: usize = 4000;

/// What the model receives when the prompt was approved without an answer.
pub(crate) const NO_ANSWER: &str = "Error: the user gave no answer (the question was dismissed or approved without a \
    reply, or no user is present). Do not assume any choice was made: state the assumption you proceed on, or stop \
    and ask the question in your reply.";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "question": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_QUESTION_CHARS,
                "description": "The question to ask the user"
            },
            "options": {
                "type": "array",
                "items": { "type": "string", "minLength": 1, "maxLength": MAX_OPTION_CHARS },
                "maxItems": MAX_OPTIONS,
                "description": "Optional distinct choices the user can pick from"
            },
            "allow_custom": {
                "type": "boolean",
                "description": "Whether the user may type their own answer instead of picking an option (default true)"
            }
        },
        "required": ["question"],
        "additionalProperties": false
    })
}

/// The arguments after trimming, checked against the limits the schema states.
struct Question {
    question: String,
    options: Vec<String>,
    allow_custom: bool,
}

fn validate(args: AskArgs) -> Result<Question, String> {
    let question = args.question.trim().to_owned();
    if question.is_empty() {
        return Err("Error: `question` must not be empty: write the question for the user.".to_owned());
    }
    if question.chars().count() > MAX_QUESTION_CHARS {
        return Err(format!("Error: `question` is longer than {MAX_QUESTION_CHARS} characters; ask a shorter question."));
    }
    let options: Vec<String> = args.options.unwrap_or_default().into_iter().map(|o| o.trim().to_owned()).collect();
    if options.len() > MAX_OPTIONS {
        return Err(format!("Error: at most {MAX_OPTIONS} options can be offered (got {}).", options.len()));
    }
    if options.iter().any(String::is_empty) {
        return Err("Error: options must not be empty strings.".to_owned());
    }
    if let Some(long) = options.iter().find(|o| o.chars().count() > MAX_OPTION_CHARS) {
        let start: String = long.chars().take(40).collect();
        return Err(format!("Error: option `{start}...` is longer than {MAX_OPTION_CHARS} characters; keep options short."));
    }
    let allow_custom = args.allow_custom.unwrap_or(true);
    if options.is_empty() && !allow_custom {
        return Err("Error: with allow_custom = false the user needs options to pick from.".to_owned());
    }
    Ok(Question { question, options, allow_custom })
}

fn parsed(input: &Value) -> Option<Question> {
    parse_args::<AskArgs>("ask_user", input.clone(), &schema(), ALIASES).ok().and_then(|a| validate(a).ok())
}

#[async_trait]
impl Tool for AskUserTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_user".to_owned(),
            description: "Ask the user a question when a decision is genuinely theirs: ambiguous requirements, a \
                choice between approaches, or before something risky. Offer up to 10 short options when the \
                answers are known; the user can also type their own unless allow_custom is false. Waits for the \
                answer. If no answer comes back, do not assume one."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        // Sequential, and never run concurrently with other calls; the daemon asks for it in every
        // permission mode (see its permission policy).
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        let q = parsed(input)?.question;
        let short: String = q.chars().take(120).collect();
        Some(format!("Ask: \"{short}{}\"", if short.len() < q.len() { "..." } else { "" }))
    }

    /// The title is the question; the detail is JSON (`question`, `options`, `allow_custom`) that
    /// clients read to draw the choices.
    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        let Some(q) = parsed(input) else { return crate::write::unreadable("Ask the user", input) };
        let detail = json!({
            "question": q.question,
            "options": q.options,
            "allow_custom": q.allow_custom,
        })
        .to_string();
        PermissionInfo { title: q.question, detail, pattern: None }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let normalized = normalize_args::<AskArgs>("ask_user", input, &schema(), ALIASES)?;
        // An invalid question is refused before anyone is asked.
        let args: AskArgs =
            serde_json::from_value(normalized.clone()).map_err(|e| format!("Error: invalid arguments for ask_user: {e}."))?;
        validate(args)?;
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: AskArgs = match parse_args("ask_user", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let q = match validate(args) {
            Ok(q) => q,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(answer) = ctx.user_note.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
            return ToolOutput::error(NO_ANSWER).with_metadata(json!({
                "question": q.question,
                "answer": null,
            }));
        };
        let answer: String = answer.chars().take(MAX_ANSWER_CHARS).collect();
        let picked = q.options.iter().find(|o| o.eq_ignore_ascii_case(&answer)).cloned();
        let text = match &picked {
            Some(o) => format!("The user chose: \"{o}\""),
            None => format!("The user answered: \"{answer}\""),
        };
        ToolOutput::ok(text).with_metadata(json!({
            "question": q.question,
            "answer": answer,
            "option": picked,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::test_ctx;

    #[tokio::test]
    async fn no_answer_is_an_error_and_never_a_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        let input = json!({"question": "Use tabs or spaces?", "options": ["tabs", "spaces"]});
        for note in [None, Some(String::new()), Some("   ".to_owned())] {
            ctx.user_note = note.clone();
            let out = AskUserTool.run(input.clone(), ctx.clone()).await;
            assert!(out.is_error, "{note:?}: {}", out.content);
            assert!(out.content.contains("no answer"), "{}", out.content);
            assert!(!out.content.to_lowercase().contains("confirmed"), "{}", out.content);
            assert!(out.metadata["answer"].is_null());
        }
        ctx.user_note = Some(" Spaces ".to_owned());
        let out = AskUserTool.run(input.clone(), ctx.clone()).await;
        assert!(!out.is_error);
        assert_eq!(out.content, "The user chose: \"spaces\"");
        ctx.user_note = Some("two-space indent".to_owned());
        let out = AskUserTool.run(input, ctx).await;
        assert_eq!(out.content, "The user answered: \"two-space indent\"");
    }

    #[test]
    fn invalid_questions_are_refused_before_anyone_is_asked() {
        let t = AskUserTool;
        assert!(t.normalize(json!({"question": "   "})).unwrap_err().contains("must not be empty"));
        assert!(t.normalize(json!({"question": "x".repeat(MAX_QUESTION_CHARS + 1)})).is_err());
        let many: Vec<String> = (0..=MAX_OPTIONS).map(|i| format!("o{i}")).collect();
        assert!(t.normalize(json!({"question": "q?", "options": many})).unwrap_err().contains("at most"));
        assert!(t.normalize(json!({"question": "q?", "options": ["a", "y".repeat(MAX_OPTION_CHARS + 1)]})).is_err());
        assert!(t.normalize(json!({"question": "q?", "options": ["a", " "]})).is_err());
        assert!(t.normalize(json!({"question": "q?", "allow_custom": false})).is_err());
        assert!(t.normalize(json!({"prompt": "Which one?", "choices": ["a", "b"]})).is_ok());
        let schema = schema();
        assert_eq!(schema["properties"]["question"]["maxLength"], MAX_QUESTION_CHARS);
        assert_eq!(schema["properties"]["options"]["maxItems"], MAX_OPTIONS);
        assert_eq!(schema["properties"]["options"]["items"]["maxLength"], MAX_OPTION_CHARS);
    }

    #[test]
    fn the_prompt_carries_the_question_and_choices_as_json() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let info = AskUserTool.permission(&json!({"question": " Deploy now? ", "options": ["yes", "no"], "allow_custom": false}), &ctx);
        assert_eq!(info.title, "Deploy now?");
        let detail: Value = serde_json::from_str(&info.detail).unwrap();
        assert_eq!(detail["options"], json!(["yes", "no"]));
        assert_eq!(detail["allow_custom"], false);
        assert!(info.pattern.is_none());
    }
}
