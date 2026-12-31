//! Shared structured user-input and MCP/ACP elicitation models and JSON codecs.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectOption {
    pub(crate) value: String,
    pub(crate) label: String,
    pub(crate) description: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FormFieldKind {
    SingleSelect {
        options: Vec<SelectOption>,
        default: Option<String>,
    },
    MultiSelect {
        options: Vec<SelectOption>,
        default: Vec<String>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
    Boolean {
        default: bool,
    },
    Text {
        default: Option<String>,
        format: Option<String>,
        min_length: Option<usize>,
        max_length: Option<usize>,
        is_secret: bool,
    },
    Number {
        default: Option<String>,
        integer: bool,
        min: Option<f64>,
        max: Option<f64>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FormField {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) description: Option<String>,
    pub(crate) required: bool,
    pub(crate) kind: FormFieldKind,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ElicitationMode {
    Form { fields: Vec<FormField> },
    Url { url: String },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ElicitationRequest {
    pub(crate) request_id: Value,
    pub(crate) session_id: Option<String>,
    pub(crate) elicitation_id: Option<String>,
    pub(crate) title: String,
    pub(crate) message: String,
    pub(crate) mode: ElicitationMode,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ElicitationResponse {
    Accept(Option<Map<String, Value>>),
    Decline,
    Cancel,
}

impl ElicitationResponse {
    pub(crate) fn to_acp_json(&self, id: &Value) -> Value {
        let result = match self {
            Self::Accept(Some(content)) => json!({
                "action": "accept",
                "content": Value::Object(content.clone()),
            }),
            Self::Accept(None) => json!({ "action": "accept" }),
            Self::Decline => json!({ "action": "decline" }),
            Self::Cancel => json!({ "action": "cancel" }),
        };
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })
    }

    pub(crate) fn to_codex_json(&self, id: &Value) -> Value {
        let result = match self {
            Self::Accept(Some(content)) => json!({
                "action": "accept",
                "content": Value::Object(content.clone()),
            }),
            Self::Accept(None) => json!({
                "action": "accept",
                "content": Value::Null,
            }),
            Self::Decline => json!({
                "action": "decline",
                "content": Value::Null,
            }),
            Self::Cancel => json!({
                "action": "cancel",
                "content": Value::Null,
            }),
        };
        json!({
            "id": id,
            "result": result,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserInputQuestion {
    pub(crate) id: String,
    pub(crate) header: String,
    pub(crate) question: String,
    pub(crate) options: Vec<SelectOption>,
    pub(crate) allow_other: bool,
    pub(crate) is_secret: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserInputRequest {
    pub(crate) request_id: Value,
    pub(crate) item_id: String,
    pub(crate) questions: Vec<UserInputQuestion>,
}

pub(crate) fn codex_user_input_response_json(
    id: &Value,
    answers: &HashMap<String, Vec<String>>,
) -> Value {
    let mut map = Map::new();
    for (q_id, vals) in answers {
        map.insert(q_id.clone(), json!({ "answers": vals }));
    }
    json!({
        "id": id,
        "result": { "answers": Value::Object(map) },
    })
}

pub(crate) fn parse_codex_user_input(
    request_id: Value,
    params: &Value,
) -> Option<UserInputRequest> {
    let item_id = params
        .get("itemId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let raw_questions = params.get("questions").and_then(Value::as_array)?;
    let mut questions = Vec::with_capacity(raw_questions.len());
    for q in raw_questions {
        let Some(id) = q.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let header = q
            .get("header")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        let question = q
            .get("question")
            .or_else(|| q.get("prompt"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(header.as_str())
            .to_owned();
        let options: Vec<SelectOption> = q
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|opt| {
                        let label = opt.get("label").and_then(Value::as_str)?.trim();
                        if label.is_empty() {
                            return None;
                        }
                        let description = opt
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        Some(SelectOption {
                            value: label.to_owned(),
                            label: label.to_owned(),
                            description,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let is_other = q.get("isOther").and_then(Value::as_bool).unwrap_or(false);
        let is_secret = q.get("isSecret").and_then(Value::as_bool).unwrap_or(false);
        questions.push(UserInputQuestion {
            id: id.to_owned(),
            header,
            question,
            allow_other: is_other || options.is_empty(),
            options,
            is_secret,
        });
    }
    (!questions.is_empty()).then_some(UserInputRequest {
        request_id,
        item_id,
        questions,
    })
}

pub(crate) fn parse_acp_elicitation(
    request_id: Value,
    params: &Value,
) -> Option<ElicitationRequest> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let title = params
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Question")
        .to_owned();
    parse_elicitation_common(request_id, session_id, title, params)
}

pub(crate) fn parse_codex_elicitation(
    request_id: Value,
    params: &Value,
) -> Option<ElicitationRequest> {
    let server = params
        .get("serverName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = match server {
        Some(name) => format!("Question · {name}"),
        None => "Question".to_owned(),
    };
    parse_elicitation_common(request_id, None, title, params)
}

fn parse_elicitation_common(
    request_id: Value,
    session_id: Option<String>,
    title: String,
    params: &Value,
) -> Option<ElicitationRequest> {
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let elicitation_id = params
        .get("elicitationId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mode_str = params
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            if params.get("url").and_then(Value::as_str).is_some() {
                "url"
            } else {
                "form"
            }
        });

    let mode = if mode_str == "url" {
        let url = params.get("url").and_then(Value::as_str)?.trim().to_owned();
        if url.is_empty() {
            return None;
        }
        ElicitationMode::Url { url }
    } else {
        let mut fields = params
            .get("requestedSchema")
            .map(parse_requested_schema)
            .unwrap_or_default();
        if fields.is_empty()
            && let Some(questions) = params.get("questions").and_then(Value::as_array)
        {
            fields = parse_questions_as_form_fields(questions);
        }
        ElicitationMode::Form { fields }
    };

    Some(ElicitationRequest {
        request_id,
        session_id,
        elicitation_id,
        title,
        message,
        mode,
    })
}

fn parse_questions_as_form_fields(questions: &[Value]) -> Vec<FormField> {
    questions
        .iter()
        .enumerate()
        .filter_map(|(idx, q)| {
            let question = q
                .get("question")
                .or_else(|| q.get("prompt"))
                .or_else(|| q.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let key = q
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("q_{idx}"));
            let description = q
                .get("header")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != question)
                .map(str::to_owned);
            let options: Vec<SelectOption> = q
                .get("options")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|opt| {
                            if let Some(s) = opt.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                return Some(SelectOption {
                                    value: s.to_owned(),
                                    label: s.to_owned(),
                                    description: None,
                                });
                            }
                            let label = opt
                                .get("label")
                                .or_else(|| opt.get("title"))
                                .and_then(Value::as_str)?
                                .trim();
                            if label.is_empty() {
                                return None;
                            }
                            let value = opt
                                .get("value")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(label)
                                .to_owned();
                            let desc = opt
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                            Some(SelectOption {
                                value,
                                label: label.to_owned(),
                                description: desc,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let multi = q
                .get("is_multi_select")
                .or_else(|| q.get("isMultiSelect"))
                .or_else(|| q.get("multiSelect"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let kind = if options.is_empty() {
                FormFieldKind::Text {
                    default: None,
                    format: None,
                    min_length: None,
                    max_length: None,
                    is_secret: q.get("isSecret").and_then(Value::as_bool).unwrap_or(false),
                }
            } else if multi {
                FormFieldKind::MultiSelect {
                    options,
                    default: Vec::new(),
                    min_items: Some(1),
                    max_items: None,
                }
            } else {
                let default = options.first().map(|o| o.value.clone());
                FormFieldKind::SingleSelect { options, default }
            };
            Some(FormField {
                key,
                label: question.to_owned(),
                description,
                required: true,
                kind,
            })
        })
        .collect()
}

pub(crate) fn parse_requested_schema(schema: &Value) -> Vec<FormField> {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let required: HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();

    let mut fields: Vec<FormField> = props
        .iter()
        .filter_map(|(key, prop)| parse_form_field(key, prop, required.contains(key.as_str())))
        .collect();

    // Place required fields ahead of optional ones while keeping deterministic key order.
    fields.sort_by_key(|f| (!f.required, f.key.clone()));
    fields
}

fn parse_form_field(key: &str, prop: &Value, required: bool) -> Option<FormField> {
    if !prop.is_object() {
        return None;
    }
    let label = prop
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| humanize_field_key(key));
    let description = prop
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let ty = prop
        .get("type")
        .and_then(|t| {
            t.as_str().or_else(|| {
                t.as_array()
                    .and_then(|arr| arr.iter().filter_map(Value::as_str).find(|s| *s != "null"))
            })
        })
        .unwrap_or("string");

    let kind = if ty == "boolean" {
        FormFieldKind::Boolean {
            default: prop
                .get("default")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    } else if ty == "number" || ty == "integer" {
        let default = prop.get("default").and_then(|v| {
            if let Some(i) = v.as_i64() {
                Some(i.to_string())
            } else {
                v.as_f64().map(|f| f.to_string())
            }
        });
        FormFieldKind::Number {
            default,
            integer: ty == "integer",
            min: prop.get("minimum").and_then(Value::as_f64),
            max: prop.get("maximum").and_then(Value::as_f64),
        }
    } else if ty == "array" {
        let options = parse_multi_select_options(prop);
        let default = prop
            .get("default")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if !options.is_empty() {
            FormFieldKind::MultiSelect {
                options,
                default,
                min_items: prop
                    .get("minItems")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
                max_items: prop
                    .get("maxItems")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize),
            }
        } else {
            FormFieldKind::Text {
                default: (!default.is_empty()).then(|| default.join(", ")),
                format: None,
                min_length: None,
                max_length: None,
                is_secret: false,
            }
        }
    } else if let Some(options) = parse_single_select_options(prop) {
        FormFieldKind::SingleSelect {
            options,
            default: prop
                .get("default")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    } else {
        FormFieldKind::Text {
            default: prop
                .get("default")
                .and_then(Value::as_str)
                .map(str::to_owned),
            format: prop
                .get("format")
                .and_then(Value::as_str)
                .map(str::to_owned),
            min_length: prop
                .get("minLength")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            max_length: prop
                .get("maxLength")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            is_secret: prop.get("format").and_then(Value::as_str) == Some("password"),
        }
    };

    Some(FormField {
        key: key.to_owned(),
        label,
        description,
        required,
        kind,
    })
}

fn parse_single_select_options(prop: &Value) -> Option<Vec<SelectOption>> {
    for key in ["oneOf", "anyOf"] {
        if let Some(variants) = prop.get(key).and_then(Value::as_array) {
            let options: Vec<SelectOption> =
                variants.iter().filter_map(parse_const_option).collect();
            if !options.is_empty() {
                return Some(options);
            }
        }
    }
    if let Some(variants) = prop.get("enum").and_then(Value::as_array) {
        let names = prop.get("enumNames").and_then(Value::as_array);
        let options: Vec<SelectOption> = variants
            .iter()
            .enumerate()
            .filter_map(|(i, val)| {
                let value = val.as_str()?.to_owned();
                let label = names
                    .and_then(|arr| arr.get(i))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.clone());
                Some(SelectOption {
                    value,
                    label,
                    description: None,
                })
            })
            .collect();
        if !options.is_empty() {
            return Some(options);
        }
    }
    None
}

fn parse_multi_select_options(prop: &Value) -> Vec<SelectOption> {
    let Some(items) = prop.get("items") else {
        return Vec::new();
    };
    if let Some(any_of) = items.get("anyOf").and_then(Value::as_array) {
        let options: Vec<SelectOption> = any_of.iter().filter_map(parse_const_option).collect();
        if !options.is_empty() {
            return options;
        }
    }
    if let Some(one_of) = items.get("oneOf").and_then(Value::as_array) {
        let options: Vec<SelectOption> = one_of.iter().filter_map(parse_const_option).collect();
        if !options.is_empty() {
            return options;
        }
    }
    if let Some(variants) = items.get("enum").and_then(Value::as_array) {
        return variants
            .iter()
            .filter_map(|v| {
                let s = v.as_str()?.to_owned();
                Some(SelectOption {
                    value: s.clone(),
                    label: s,
                    description: None,
                })
            })
            .collect();
    }
    Vec::new()
}

fn parse_const_option(entry: &Value) -> Option<SelectOption> {
    let value = entry.get("const").and_then(Value::as_str)?.to_owned();
    let label = entry
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| value.clone());
    let description = entry
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(SelectOption {
        value,
        label,
        description,
    })
}

fn humanize_field_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut prev_sep = true;
    for ch in key.chars() {
        if ch == '_' || ch == '-' {
            out.push(' ');
            prev_sep = true;
        } else if ch.is_uppercase() && !prev_sep {
            out.push(' ');
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if prev_sep {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            prev_sep = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Only allow `http` and `https` URLs with a valid host to open in the system browser.
pub(crate) fn validate_safe_external_url(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed).ok()?;
    matches!(parsed.scheme(), "http" | "https")
        .then_some(parsed.host_str().is_some())
        .filter(|has_host| *has_host)
        .map(|_| trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_user_input_and_formats_exact_wire_response() {
        let params = json!({
            "threadId": "t1",
            "turnId": "u1",
            "itemId": "i1",
            "isBlocking": true,
            "questions": [
                {
                    "id": "q_db",
                    "header": "Target",
                    "question": "Which environment?",
                    "isOther": true,
                    "isSecret": false,
                    "options": [
                        { "label": "Staging", "description": "Safe test environment" },
                        { "label": "Production", "description": "Live traffic" }
                    ]
                },
                {
                    "id": "q_token",
                    "header": "API key",
                    "question": "Enter token",
                    "isOther": false,
                    "isSecret": true,
                    "options": null
                }
            ]
        });
        let req = parse_codex_user_input(json!(42), &params).unwrap();
        assert_eq!(req.questions.len(), 2);
        assert_eq!(req.questions[0].options.len(), 2);
        assert!(req.questions[0].allow_other);
        assert!(req.questions[1].allow_other);
        assert!(req.questions[1].is_secret);

        let mut answers = HashMap::new();
        answers.insert("q_db".into(), vec!["Staging".into()]);
        let wire = codex_user_input_response_json(&req.request_id, &answers);
        assert_eq!(
            wire,
            json!({
                "id": 42,
                "result": {
                    "answers": {
                        "q_db": { "answers": ["Staging"] }
                    }
                }
            })
        );
    }

    #[test]
    fn parses_acp_and_mcp_form_and_url_elicitations() {
        let acp_params = json!({
            "sessionId": "s1",
            "mode": "form",
            "message": "Select rollout options",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "strategy": {
                        "type": "string",
                        "title": "Strategy",
                        "oneOf": [
                            { "const": "safe", "title": "Safe rollout" },
                            { "const": "fast", "title": "Fast rollout" }
                        ],
                        "default": "safe"
                    },
                    "regions": {
                        "type": "array",
                        "title": "Regions",
                        "items": {
                            "anyOf": [
                                { "const": "us", "title": "US" },
                                { "const": "eu", "title": "EU" }
                            ]
                        },
                        "minItems": 1
                    },
                    "dryRun": {
                        "type": "boolean",
                        "default": true
                    },
                    "retries": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 5,
                        "default": 2
                    }
                },
                "required": ["strategy", "regions"]
            }
        });
        let req = parse_acp_elicitation(json!(7), &acp_params).unwrap();
        assert_eq!(req.session_id.as_deref(), Some("s1"));
        let ElicitationMode::Form { fields } = req.mode else {
            panic!("expected form mode");
        };
        assert_eq!(fields.len(), 4);
        assert!(fields[0].required && fields[1].required);
        assert!(!fields[2].required && !fields[3].required);

        let mut content = Map::new();
        content.insert("strategy".into(), json!("safe"));
        content.insert("regions".into(), json!(["us", "eu"]));
        let resp = ElicitationResponse::Accept(Some(content)).to_acp_json(&json!(7));
        assert_eq!(resp["result"]["action"], "accept");
        assert_eq!(resp["result"]["content"]["strategy"], "safe");

        let url_params = json!({
            "serverName": "github",
            "threadId": "t1",
            "mode": "url",
            "elicitationId": "el-1",
            "message": "Authorize GitHub access",
            "url": "https://example.com/oauth"
        });
        let url_req = parse_codex_elicitation(json!("srv-1"), &url_params).unwrap();
        assert_eq!(url_req.title, "Question · github");
        assert_eq!(url_req.elicitation_id.as_deref(), Some("el-1"));
        assert_eq!(
            url_req.mode,
            ElicitationMode::Url {
                url: "https://example.com/oauth".into()
            }
        );
        assert_eq!(
            validate_safe_external_url("https://example.com/oauth"),
            Some("https://example.com/oauth")
        );
        assert_eq!(validate_safe_external_url("javascript:alert(1)"), None);
        assert_eq!(
            validate_safe_external_url("file:///C:/Windows/win.ini"),
            None
        );

        // Nullable JSON Schema type arrays, anyOf single-select, and questions-shaped payloads.
        let nullable_schema = json!({
            "type": "object",
            "properties": {
                "target": {
                    "type": ["string", "null"],
                    "anyOf": [
                        { "const": "dev", "title": "Development" },
                        { "const": "prod", "title": "Production" }
                    ]
                },
                "confirm": {
                    "type": ["boolean", "null"],
                    "default": true
                }
            },
            "required": ["target"]
        });
        let parsed_nullable = parse_requested_schema(&nullable_schema);
        assert_eq!(parsed_nullable.len(), 2);
        assert!(matches!(
            &parsed_nullable[0].kind,
            FormFieldKind::SingleSelect { options, .. } if options.len() == 2
        ));
        assert!(matches!(
            &parsed_nullable[1].kind,
            FormFieldKind::Boolean { default: true }
        ));

        let question_shaped = json!({
            "sessionId": "s2",
            "questions": [
                {
                    "id": "choice",
                    "question": "Pick an option",
                    "options": ["Alpha", "Beta"]
                }
            ]
        });
        let q_req = parse_acp_elicitation(json!(9), &question_shaped).unwrap();
        let ElicitationMode::Form { fields: q_fields } = q_req.mode else {
            panic!("expected form mode");
        };
        assert_eq!(q_fields.len(), 1);
        assert_eq!(q_fields[0].label, "Pick an option");
        assert!(matches!(
            &q_fields[0].kind,
            FormFieldKind::SingleSelect { options, .. } if options.len() == 2
        ));
    }
}
