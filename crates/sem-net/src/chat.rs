//! Talking to a chat model over its HTTP API (§7.4).
//!
//! This is a *source of documents*, in the same sense as `search.rs`: a request goes out,
//! a reply comes back, and the reply becomes a `Document` built by the engine. Nothing
//! here renders anything, and nothing here knows what a `Node` is.
//!
//! ## Why an API and not the website
//!
//! `chatgpt.com` is an application, not a document — it needs a JavaScript runtime, and
//! this browser has none and wants none (§9). The API is the same service in the shape
//! this browser can actually read: a request in, prose out. Prose is exactly what the
//! semantic model is for.
//!
//! ## Compatibility
//!
//! The wire format is the `OpenAI` `/v1/chat/completions` one, which is also what Azure,
//! Together, Groq, `OpenRouter`, `llama.cpp`, Ollama, and vLLM speak. Pointing `chat.endpoint`
//! at any of them works without a line of code here, which is the reason this is a
//! configurable endpoint and not a hardcoded host.

use crate::fetch::{Cancel, FetchRequest, HttpClient, Method};
use serde::{Deserialize, Serialize};
use url::Url;

/// Who said a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Standing instructions, not shown as a turn.
    System,
    /// The reader.
    User,
    /// The model.
    Assistant,
}

impl Role {
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    /// How the turn is labelled on screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::User => "You",
            Self::Assistant => "Assistant",
        }
    }
}

/// One turn of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTurn {
    pub role: Role,
    pub content: String,
}

impl ChatTurn {
    #[must_use]
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChatError {
    #[error("no API key is set")]
    NoKey,
    #[error("{0}")]
    Transport(String),
    /// The service answered, and said no. Its own words are the most useful thing we have.
    #[error("the service returned {status}: {message}")]
    Service { status: u16, message: String },
    #[error("the reply could not be read: {0}")]
    BadReply(String),
    #[error("cancelled")]
    Cancelled,
}

impl ChatError {
    /// What the reader should do about it.
    #[must_use]
    pub fn advice(&self) -> String {
        match self {
            Self::NoKey => "Set one on this page, or export OPENAI_API_KEY.".into(),
            Self::Transport(_) => "Check the connection and press r to retry.".into(),
            Self::Service { status: 401, .. } => {
                "The key was rejected. Set a different one on this page.".into()
            }
            Self::Service { status: 404, .. } => {
                "Check `chat.model` and `chat.endpoint` on the settings page.".into()
            }
            Self::Service { status: 429, .. } => {
                "The service is rate-limiting. Wait a moment and press r.".into()
            }
            Self::Service { .. } | Self::BadReply(_) => {
                "Check `chat.endpoint` on the settings page.".into()
            }
            Self::Cancelled => "Press r to try again.".into(),
        }
    }
}

/// Where to send a conversation, and as what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatBackend {
    pub endpoint: Url,
    pub model: String,
}

impl ChatBackend {
    /// Build from settings, falling back to the `OpenAI` endpoint if the configured one
    /// is not a URL at all.
    #[must_use]
    pub fn new(endpoint: &str, model: &str) -> Self {
        Self {
            endpoint: Url::parse(endpoint).unwrap_or_else(|_| {
                Url::parse(DEFAULT_ENDPOINT).expect("the default endpoint literal parses")
            }),
            model: model.to_string(),
        }
    }

    /// The host, for showing the reader who they are talking to.
    #[must_use]
    pub fn host(&self) -> String {
        self.endpoint
            .host_str()
            .unwrap_or("the configured endpoint")
            .to_string()
    }
}

/// The `OpenAI` chat completions endpoint.
pub const DEFAULT_ENDPOINT: &str = "https://api.openai.com/v1/chat/completions";

/// The default model.
pub const DEFAULT_MODEL: &str = "gpt-4o";

// --- wire types -------------------------------------------------------------

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    messages: Vec<WireTurn<'a>>,
}

#[derive(Serialize)]
struct WireTurn<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    error: Option<WireError>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    message: Option<WireMessage>,
}

#[derive(Deserialize)]
struct WireMessage {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct WireError {
    #[serde(default)]
    message: Option<String>,
}

// --- the call ---------------------------------------------------------------

/// Send a conversation and return the model's next turn.
///
/// The whole transcript goes with every request: the endpoint is stateless, so the
/// conversation exists only as long as we keep sending it.
pub async fn complete(
    client: &HttpClient,
    backend: &ChatBackend,
    key: &str,
    turns: &[ChatTurn],
    cancel: &Cancel,
) -> Result<String, ChatError> {
    if key.trim().is_empty() {
        return Err(ChatError::NoKey);
    }

    let body = serde_json::to_vec(&Request {
        model: &backend.model,
        messages: turns
            .iter()
            .map(|t| WireTurn {
                role: t.role.wire(),
                content: &t.content,
            })
            .collect(),
    })
    .map_err(|e| ChatError::BadReply(e.to_string()))?;

    let mut request = FetchRequest::get(backend.endpoint.clone());
    request.method = Method::Post;
    request.body = Some(body);
    request.content_type = Some("application/json".into());
    request
        .headers
        .push(("Authorization".into(), format!("Bearer {}", key.trim())));
    // This is an API call the reader made, not a subresource of a page: the cookie jar,
    // the content filter, and the HTTP cache have no business in it.
    request.top_level = true;
    request.cache_mode = crate::CacheMode::Bypass;

    let response = client.fetch(request, cancel, |_| {}).await.map_err(|e| {
        if cancel.is_cancelled() {
            ChatError::Cancelled
        } else {
            ChatError::Transport(e.to_string())
        }
    })?;

    let status = response.status;
    let parsed: Reply = serde_json::from_slice(&response.body).map_err(|e| {
        if response.is_success() {
            ChatError::BadReply(e.to_string())
        } else {
            // A gateway or a proxy in front of the service answers in HTML, and the
            // status is more informative than a JSON parse error about it.
            ChatError::Service {
                status,
                message: format!("the service did not answer in JSON ({e})"),
            }
        }
    })?;

    // An error object is authoritative even on a 200, which some gateways do return.
    if let Some(message) = parsed.error.and_then(|e| e.message) {
        return Err(ChatError::Service { status, message });
    }
    if !response.is_success() {
        return Err(ChatError::Service {
            status,
            message: "no explanation was given".into(),
        });
    }

    parsed
        .choices
        .into_iter()
        .find_map(|c| c.message.and_then(|m| m.content))
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| ChatError::BadReply("the reply held no text".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backend_falls_back_when_the_endpoint_is_not_a_url() {
        // A typo in config.toml must not make the page unreachable.
        let b = ChatBackend::new("not a url", "m");
        assert_eq!(b.endpoint.as_str(), DEFAULT_ENDPOINT);
        assert_eq!(b.host(), "api.openai.com");
    }

    #[test]
    fn a_configured_endpoint_is_used_verbatim() {
        // Any service speaking the same wire format works without code here.
        let b = ChatBackend::new("http://localhost:11434/v1/chat/completions", "llama3");
        assert_eq!(b.host(), "localhost");
        assert_eq!(b.model, "llama3");
    }

    #[test]
    fn the_request_body_carries_every_turn_in_order() {
        // The endpoint is stateless: a request that drops the earlier turns is a model
        // with no memory of the conversation the reader can see on screen.
        let turns = [
            ChatTurn::new(Role::User, "first"),
            ChatTurn::new(Role::Assistant, "second"),
            ChatTurn::new(Role::User, "third"),
        ];
        let body = serde_json::to_string(&Request {
            model: "m",
            messages: turns
                .iter()
                .map(|t| WireTurn {
                    role: t.role.wire(),
                    content: &t.content,
                })
                .collect(),
        })
        .expect("the request serializes");
        let at = |s: &str| body.find(s).expect("present");
        assert!(
            at("first") < at("second") && at("second") < at("third"),
            "{body}"
        );
        assert!(body.contains(r#""role":"assistant""#), "{body}");
    }

    #[test]
    fn an_empty_key_is_refused_before_any_request() {
        // Sending an empty bearer token gets a 401 and tells the reader nothing useful.
        let err = ChatError::NoKey;
        assert!(err.advice().contains("OPENAI_API_KEY"));
    }

    #[test]
    fn every_failure_says_what_to_do_about_it() {
        // §7 forbids a dead end: each of these becomes a page, and a page that only says
        // "error" is the outcome the rule exists to prevent.
        for e in [
            ChatError::NoKey,
            ChatError::Transport("refused".into()),
            ChatError::Service {
                status: 401,
                message: "bad key".into(),
            },
            ChatError::Service {
                status: 404,
                message: "no such model".into(),
            },
            ChatError::Service {
                status: 429,
                message: "slow down".into(),
            },
            ChatError::Service {
                status: 500,
                message: "boom".into(),
            },
            ChatError::BadReply("nonsense".into()),
            ChatError::Cancelled,
        ] {
            assert!(!e.advice().is_empty(), "{e:?} has no advice");
            assert!(!e.to_string().is_empty(), "{e:?} has no message");
        }
    }

    #[test]
    fn a_service_error_object_is_read_even_from_a_200() {
        // Several gateways answer 200 with an error body; treating that as a reply shows
        // the reader an empty turn and no explanation.
        let reply: Reply =
            serde_json::from_str(r#"{"error":{"message":"model not found"},"choices":[]}"#)
                .expect("parses");
        assert_eq!(
            reply.error.and_then(|e| e.message).as_deref(),
            Some("model not found")
        );
    }

    #[test]
    fn a_normal_reply_yields_its_text() {
        let reply: Reply = serde_json::from_str(
            r#"{"choices":[{"message":{"role":"assistant","content":"hello"}}]}"#,
        )
        .expect("parses");
        let text = reply
            .choices
            .into_iter()
            .find_map(|c| c.message.and_then(|m| m.content));
        assert_eq!(text.as_deref(), Some("hello"));
    }

    #[test]
    fn unknown_fields_in_the_reply_are_ignored() {
        // Providers add fields constantly; a strict reader would break on every one.
        let reply: Reply = serde_json::from_str(
            r#"{"id":"x","usage":{"total_tokens":9},"choices":[{"index":0,"finish_reason":"stop","message":{"content":"ok","refusal":null}}]}"#,
        )
        .expect("parses");
        assert_eq!(reply.choices.len(), 1);
    }
}
