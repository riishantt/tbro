//! Forms: the model, and the wire-level serialization that makes submissions actually work.
//!
//! §13.4 is the reason this module is as long as it is. Extracting fields is the easy
//! half; producing the *exact bytes* a server expects is what decides whether an
//! authenticated POST returns 200 or 403. The rules encoded here — hidden fields
//! resubmitted verbatim, only the activated submit button contributing a pair, unchecked
//! checkboxes absent rather than `false`, GET replacing the query string rather than
//! appending to it — are each covered by a test at the bottom of the file.

use crate::ids::{FieldId, FormId, NodeId};
use crate::inference::Inference;
use crate::safetext::SafeText;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use url::Url;

/// What a form is for. Inferred structurally and multilingually (§13.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormIntent {
    Login,
    Registration,
    Search,
    Newsletter,
    Comment,
    Checkout,
    Filter,
    Contact,
    #[default]
    Unknown,
}

impl FormIntent {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Login => "Login",
            Self::Registration => "Sign up",
            Self::Search => "Search",
            Self::Newsletter => "Newsletter",
            Self::Comment => "Comment",
            Self::Checkout => "Checkout",
            Self::Filter => "Filter",
            Self::Contact => "Contact",
            Self::Unknown => "Form",
        }
    }

    /// Login is expanded by default whenever present (§13.2).
    #[must_use]
    pub const fn expanded_by_default(self) -> bool {
        matches!(self, Self::Login)
    }
}

/// HTTP method for the submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum FormMethod {
    #[default]
    Get,
    Post,
    /// `<form method="dialog">` — no request is made.
    Dialog,
}

impl FormMethod {
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "post" => Self::Post,
            "dialog" => Self::Dialog,
            _ => Self::Get,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Dialog => "DIALOG",
        }
    }
}

/// Form body encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    #[default]
    UrlEncoded,
    Multipart,
    TextPlain,
}

impl Encoding {
    #[must_use]
    pub fn parse(s: &str) -> Self {
        let s = s.trim().to_ascii_lowercase();
        if s.starts_with("multipart/form-data") {
            Self::Multipart
        } else if s.starts_with("text/plain") {
            Self::TextPlain
        } else {
            Self::UrlEncoded
        }
    }
}

/// Where a form renders (§13.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputPlacement {
    /// Centered in the left pane — this page exists to perform this action.
    PrimaryContent,
    /// The normal case: a control in the right pane.
    #[default]
    ContextualControl,
}

/// Every input type we extract (§13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Password,
    Email,
    Search,
    Number,
    Tel,
    Url,
    Date,
    Time,
    DateTimeLocal,
    Month,
    Week,
    Color,
    Range,
    Checkbox,
    Radio,
    Select,
    Textarea,
    File,
    Hidden,
    Submit,
    Reset,
    Button,
    /// `<input type="image">` — a graphical submit button.
    ImageSubmit,
}

impl FieldKind {
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "password" => Self::Password,
            "email" => Self::Email,
            "search" => Self::Search,
            "number" => Self::Number,
            "tel" => Self::Tel,
            "url" => Self::Url,
            "date" => Self::Date,
            "time" => Self::Time,
            "datetime-local" => Self::DateTimeLocal,
            "month" => Self::Month,
            "week" => Self::Week,
            "color" => Self::Color,
            "range" => Self::Range,
            "checkbox" => Self::Checkbox,
            "radio" => Self::Radio,
            "file" => Self::File,
            "hidden" => Self::Hidden,
            "submit" => Self::Submit,
            "reset" => Self::Reset,
            "button" => Self::Button,
            "image" => Self::ImageSubmit,
            _ => Self::Text,
        }
    }

    /// Human name used by the last-resort label fallback: `"<Kind> field"`.
    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Password => "Password",
            Self::Email => "Email",
            Self::Search => "Search",
            Self::Number => "Number",
            Self::Tel => "Phone",
            Self::Url => "URL",
            Self::Date => "Date",
            Self::Time => "Time",
            Self::DateTimeLocal => "Date and time",
            Self::Month => "Month",
            Self::Week => "Week",
            Self::Color => "Colour",
            Self::Range => "Range",
            Self::Checkbox => "Checkbox",
            Self::Radio => "Choice",
            Self::Select => "Selection",
            Self::Textarea => "Message",
            Self::File => "File",
            Self::Hidden => "Hidden",
            Self::Submit | Self::ImageSubmit => "Submit",
            Self::Reset => "Reset",
            Self::Button => "Button",
        }
    }

    /// Never shown on screen, never editable, always resubmitted.
    #[must_use]
    pub const fn is_hidden(self) -> bool {
        matches!(self, Self::Hidden)
    }

    /// Buttons do not contribute a name/value pair unless activated.
    #[must_use]
    pub const fn is_button(self) -> bool {
        matches!(
            self,
            Self::Submit | Self::Reset | Self::Button | Self::ImageSubmit
        )
    }

    /// Value must be masked on screen and never logged.
    #[must_use]
    pub const fn is_secret(self) -> bool {
        matches!(self, Self::Password)
    }

    /// Editable free text.
    #[must_use]
    pub const fn is_text_entry(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Password
                | Self::Email
                | Self::Search
                | Self::Number
                | Self::Tel
                | Self::Url
                | Self::Date
                | Self::Time
                | Self::DateTimeLocal
                | Self::Month
                | Self::Week
                | Self::Color
                | Self::Range
                | Self::Textarea
        )
    }
}

/// One option of a `<select>` or one radio in a group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceOption {
    /// The value submitted. Per HTML, defaults to the label when `value` is absent.
    pub value: String,
    pub label: SafeText,
    pub disabled: bool,
    /// `<optgroup label>`.
    pub group: Option<SafeText>,
}

impl ChoiceOption {
    #[must_use]
    pub fn new(value: impl Into<String>, label: impl AsRef<str>) -> Self {
        Self {
            value: value.into(),
            label: SafeText::sanitize(label).collapse_whitespace(),
            disabled: false,
            group: None,
        }
    }
}

/// The current, editable state of a field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FieldState {
    /// Free text, and the verbatim payload of hidden fields.
    Text { value: String },
    /// A checkbox: submits `value` only when `checked`.
    Toggle { checked: bool, value: String },
    /// A `<select>` or a coalesced radio group; indices into `Field::options`.
    Choice { selected: Vec<usize> },
    /// File upload targets.
    Files { paths: Vec<PathBuf> },
    /// Buttons and anything with no submittable state of its own.
    Inert,
}

impl FieldState {
    #[must_use]
    pub fn text(v: impl Into<String>) -> Self {
        Self::Text { value: v.into() }
    }
}

/// One extracted input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub id: FieldId,
    pub kind: FieldKind,
    /// The wire name. A field without one is not submitted (per HTML).
    pub name: Option<String>,
    /// Never `"Input 1"` — see the label cascade in `sem-classify`.
    pub label: Inference<String>,
    pub state: FieldState,
    /// The value the page shipped, kept so `R` can reset the form.
    pub initial: FieldState,
    pub options: Vec<ChoiceOption>,
    pub placeholder: Option<SafeText>,
    pub help: Option<SafeText>,
    pub required: bool,
    /// Excluded from submission entirely (§13.4).
    pub disabled: bool,
    /// Included in submission but not editable (§13.4).
    pub readonly: bool,
    pub multiple: bool,
    pub max_length: Option<u32>,
    pub autocomplete: Option<String>,
    /// Position in reading order, for the `(dialog)` / origin hints.
    pub node_id: Option<NodeId>,
    /// Distinguishes two fields that resolved to the same label (§13.1).
    pub origin_hint: Option<String>,
}

impl Field {
    #[must_use]
    pub fn new(id: FieldId, kind: FieldKind, label: Inference<String>) -> Self {
        let state = match kind {
            FieldKind::Checkbox | FieldKind::Radio => FieldState::Toggle {
                checked: false,
                value: "on".into(),
            },
            FieldKind::Select => FieldState::Choice {
                selected: Vec::new(),
            },
            FieldKind::File => FieldState::Files { paths: Vec::new() },
            k if k.is_button() => FieldState::Inert,
            _ => FieldState::Text {
                value: String::new(),
            },
        };
        Self {
            id,
            kind,
            name: None,
            label,
            initial: state.clone(),
            state,
            options: Vec::new(),
            placeholder: None,
            help: None,
            required: false,
            disabled: false,
            readonly: false,
            multiple: false,
            max_length: None,
            autocomplete: None,
            node_id: None,
            origin_hint: None,
        }
    }

    /// Display label, including the disambiguating origin hint when one exists.
    #[must_use]
    pub fn display_label(&self) -> String {
        match &self.origin_hint {
            Some(h) => format!("{} ({})", self.label.value, h),
            None => self.label.value.clone(),
        }
    }

    /// The value shown in the UI. Passwords are masked here so no call site can forget.
    #[must_use]
    pub fn display_value(&self) -> String {
        match &self.state {
            FieldState::Text { value } => {
                if self.kind.is_secret() {
                    "•".repeat(value.chars().count())
                } else {
                    value.clone()
                }
            }
            FieldState::Toggle { checked, .. } => {
                (if *checked { "[x]" } else { "[ ]" }).to_string()
            }
            FieldState::Choice { selected } => selected
                .iter()
                .filter_map(|&i| self.options.get(i))
                .map(|o| o.label.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            FieldState::Files { paths } => paths
                .iter()
                .map(|p| {
                    p.file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
                })
                .collect::<Vec<_>>()
                .join(", "),
            FieldState::Inert => String::new(),
        }
    }

    /// Restore the value the page shipped with.
    pub fn reset(&mut self) {
        self.state = self.initial.clone();
    }

    /// True when the field participates in submission at all.
    ///
    /// `disabled` is excluded; `readonly` is *included* — that asymmetry is in the HTML
    /// spec and getting it wrong silently drops fields servers require.
    #[must_use]
    pub fn is_submittable(&self) -> bool {
        !self.disabled
            && self.name.as_ref().is_some_and(|n| !n.is_empty())
            && !self.kind.is_button()
    }

    /// Name/value pairs this field contributes, in document order.
    #[must_use]
    pub fn wire_pairs(&self) -> Vec<(String, WireValue)> {
        if !self.is_submittable() {
            return Vec::new();
        }
        let Some(name) = self.name.clone() else {
            return Vec::new();
        };
        match &self.state {
            FieldState::Text { value } => vec![(name, WireValue::Text(value.clone()))],
            // An unchecked checkbox is absent entirely — not `false`, not empty.
            FieldState::Toggle { checked, value } => {
                if *checked {
                    vec![(name, WireValue::Text(value.clone()))]
                } else {
                    Vec::new()
                }
            }
            // `<select multiple>` submits repeated keys.
            FieldState::Choice { selected } => selected
                .iter()
                .filter_map(|&i| self.options.get(i))
                .filter(|o| !o.disabled)
                .map(|o| (name.clone(), WireValue::Text(o.value.clone())))
                .collect(),
            FieldState::Files { paths } => {
                if paths.is_empty() {
                    // An empty file input still sends an empty part.
                    vec![(name, WireValue::File { path: None })]
                } else {
                    paths
                        .iter()
                        .map(|p| {
                            (
                                name.clone(),
                                WireValue::File {
                                    path: Some(p.clone()),
                                },
                            )
                        })
                        .collect()
                }
            }
            FieldState::Inert => Vec::new(),
        }
    }
}

/// A submit button. Only the activated one contributes its pair (§13.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitButton {
    pub field_id: FieldId,
    pub label: SafeText,
    pub name: Option<String>,
    pub value: Option<String>,
    /// `formaction` overrides the form's `action`.
    pub form_action: Option<Url>,
    /// `formmethod` overrides the form's `method`.
    pub form_method: Option<FormMethod>,
    /// `formenctype` overrides the form's `enctype`.
    pub form_enctype: Option<Encoding>,
    pub disabled: bool,
}

impl SubmitButton {
    #[must_use]
    pub fn new(field_id: FieldId, label: impl AsRef<str>) -> Self {
        Self {
            field_id,
            label: SafeText::sanitize(label).collapse_whitespace(),
            name: None,
            value: None,
            form_action: None,
            form_method: None,
            form_enctype: None,
            disabled: false,
        }
    }
}

/// A value on the wire — text, or a file to stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireValue {
    Text(String),
    File { path: Option<PathBuf> },
}

/// One extracted form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Form {
    pub id: FormId,
    /// Already resolved against the document base URL.
    pub action: Url,
    pub method: FormMethod,
    pub enctype: Encoding,
    pub name: Option<String>,
    /// Group heading in the inputs panel.
    pub label: Inference<String>,
    pub intent: Inference<FormIntent>,
    pub fields: Vec<Field>,
    pub submits: Vec<SubmitButton>,
    pub placement: InputPlacement,
    /// e.g. `"dialog"`, `"sidebar"` — shown when two forms would otherwise look alike.
    pub origin_hint: Option<String>,
    /// Where the form sat in reading order.
    pub node_id: Option<NodeId>,
    /// Expanded state in the UI. Login starts expanded (§13.2).
    pub expanded: bool,
}

impl Form {
    #[must_use]
    pub fn new(id: FormId, action: Url) -> Self {
        Self {
            id,
            action,
            method: FormMethod::Get,
            enctype: Encoding::UrlEncoded,
            name: None,
            label: Inference::fallback("Form".into()),
            intent: Inference::fallback(FormIntent::Unknown),
            fields: Vec::new(),
            submits: Vec::new(),
            placement: InputPlacement::ContextualControl,
            origin_hint: None,
            node_id: None,
            expanded: false,
        }
    }

    #[must_use]
    pub fn field(&self, id: FieldId) -> Option<&Field> {
        self.fields.iter().find(|f| f.id == id)
    }

    pub fn field_mut(&mut self, id: FieldId) -> Option<&mut Field> {
        self.fields.iter_mut().find(|f| f.id == id)
    }

    /// Fields the user can see and edit — everything except hidden fields and buttons.
    pub fn visible_fields(&self) -> impl Iterator<Item = &Field> {
        self.fields
            .iter()
            .filter(|f| !f.kind.is_hidden() && !f.kind.is_button())
    }

    #[must_use]
    pub fn visible_field_count(&self) -> usize {
        self.visible_fields().count()
    }

    /// Display heading for the inputs panel.
    #[must_use]
    pub fn display_label(&self) -> String {
        match &self.origin_hint {
            Some(h) => format!("{} ({})", self.label.value, h),
            None => self.label.value.clone(),
        }
    }

    pub fn reset(&mut self) {
        for f in &mut self.fields {
            f.reset();
        }
    }

    /// Serialize this form into a concrete request.
    ///
    /// `activated` selects which submit button was pressed. `None` means the form was
    /// submitted by pressing Enter in a field, which per HTML activates the *first*
    /// non-disabled submit button — so it still contributes its pair.
    #[must_use]
    pub fn build_request(&self, activated: Option<FieldId>) -> SubmitRequest {
        let button = activated
            .and_then(|id| self.submits.iter().find(|b| b.field_id == id))
            .or_else(|| self.submits.iter().find(|b| !b.disabled));

        let action = button
            .and_then(|b| b.form_action.clone())
            .unwrap_or_else(|| self.action.clone());
        let method = button.and_then(|b| b.form_method).unwrap_or(self.method);
        let enctype = button.and_then(|b| b.form_enctype).unwrap_or(self.enctype);

        // Field order as it appeared in the document (§13.4), with the activated
        // button's own pair emitted at its document position among the fields.
        let mut pairs: Vec<(String, WireValue)> = Vec::new();
        for f in &self.fields {
            if f.kind.is_button() {
                // Only the activated button contributes, and only with a non-empty name.
                if let Some(b) = button {
                    if b.field_id == f.id {
                        if let Some(n) = &b.name {
                            if !n.is_empty() {
                                let v = b.value.clone().unwrap_or_default();
                                pairs.push((n.clone(), WireValue::Text(v)));
                            }
                        }
                    }
                }
                continue;
            }
            pairs.extend(f.wire_pairs());
        }

        SubmitRequest::build(action, method, enctype, pairs)
    }

    /// True when this form has the shape of a credential form.
    #[must_use]
    pub fn has_password_field(&self) -> bool {
        self.fields
            .iter()
            .any(|f| f.kind == FieldKind::Password && !f.disabled)
    }

    #[must_use]
    pub fn has_email_field(&self) -> bool {
        self.fields.iter().any(|f| {
            f.kind == FieldKind::Email
                || f.name.as_deref().is_some_and(|n| {
                    let n = n.to_ascii_lowercase();
                    n.contains("email") || n.contains("mail")
                })
        })
    }
}

/// A fully-formed request ready for the network layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitRequest {
    pub method: FormMethod,
    pub url: Url,
    pub body: Option<Vec<u8>>,
    pub content_type: Option<String>,
    /// File paths the network layer must stream into a multipart body.
    pub files: Vec<(String, PathBuf)>,
}

impl SubmitRequest {
    fn build(
        mut action: Url,
        method: FormMethod,
        enctype: Encoding,
        pairs: Vec<(String, WireValue)>,
    ) -> Self {
        match method {
            FormMethod::Dialog => Self {
                method,
                url: action,
                body: None,
                content_type: None,
                files: Vec::new(),
            },
            FormMethod::Get => {
                // GET *replaces* the action URL's query string; it never appends to it.
                let text: Vec<(String, String)> = pairs
                    .into_iter()
                    .map(|(k, v)| {
                        let s = match v {
                            WireValue::Text(t) => t,
                            WireValue::File { path } => path
                                .and_then(|p| {
                                    p.file_name().map(|n| n.to_string_lossy().into_owned())
                                })
                                .unwrap_or_default(),
                        };
                        (k, s)
                    })
                    .collect();
                action.set_query(Some(&urlencode_pairs(&text)));
                action.set_fragment(None);
                Self {
                    method,
                    url: action,
                    body: None,
                    content_type: None,
                    files: Vec::new(),
                }
            }
            FormMethod::Post => match enctype {
                Encoding::Multipart => {
                    let boundary = make_boundary();
                    let (body, files) = multipart_body(&pairs, &boundary);
                    Self {
                        method,
                        url: action,
                        body: Some(body),
                        content_type: Some(format!("multipart/form-data; boundary={boundary}")),
                        files,
                    }
                }
                Encoding::TextPlain => {
                    let mut s = String::new();
                    for (k, v) in &pairs {
                        if let WireValue::Text(t) = v {
                            s.push_str(k);
                            s.push('=');
                            s.push_str(t);
                            s.push_str("\r\n");
                        }
                    }
                    Self {
                        method,
                        url: action,
                        body: Some(s.into_bytes()),
                        content_type: Some("text/plain;charset=UTF-8".into()),
                        files: Vec::new(),
                    }
                }
                Encoding::UrlEncoded => {
                    let text: Vec<(String, String)> = pairs
                        .into_iter()
                        .map(|(k, v)| match v {
                            WireValue::Text(t) => (k, t),
                            // A urlencoded form with a file input sends only the filename.
                            WireValue::File { path } => (
                                k,
                                path.and_then(|p| {
                                    p.file_name().map(|n| n.to_string_lossy().into_owned())
                                })
                                .unwrap_or_default(),
                            ),
                        })
                        .collect();
                    Self {
                        method,
                        url: action,
                        body: Some(urlencode_pairs(&text).into_bytes()),
                        content_type: Some("application/x-www-form-urlencoded".into()),
                        files: Vec::new(),
                    }
                }
            },
        }
    }

    /// Body as UTF-8 for tests and the wire-golden snapshots.
    #[must_use]
    pub fn body_string(&self) -> String {
        self.body
            .as_ref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }
}

/// `application/x-www-form-urlencoded`, implemented directly because its rules differ
/// from generic percent-encoding: space becomes `+`, and the unreserved set is narrow.
#[must_use]
pub fn urlencode_pairs(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        urlencode_into(&mut out, k);
        out.push('=');
        urlencode_into(&mut out, v);
    }
    out
}

fn urlencode_into(out: &mut String, s: &str) {
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(hex_upper(b >> 4));
                out.push(hex_upper(b & 0x0f));
            }
        }
    }
}

const fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'A' + (n - 10)) as char,
    }
}

/// Boundary that cannot collide with the payload: fixed prefix plus process-unique bits.
fn make_boundary() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    format!("----TbroBoundary{t:016x}{n:08x}")
}

/// Build a `multipart/form-data` body. File parts are emitted with an empty payload and
/// their paths returned separately so the network layer can stream them rather than
/// loading whole uploads into memory.
fn multipart_body(
    pairs: &[(String, WireValue)],
    boundary: &str,
) -> (Vec<u8>, Vec<(String, PathBuf)>) {
    let mut body = Vec::new();
    let mut files = Vec::new();
    for (name, value) in pairs {
        body.extend_from_slice(b"--");
        body.extend_from_slice(boundary.as_bytes());
        body.extend_from_slice(b"\r\n");
        match value {
            WireValue::Text(t) => {
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"\r\n\r\n",
                        escape_quotes(name)
                    )
                    .as_bytes(),
                );
                body.extend_from_slice(t.as_bytes());
            }
            WireValue::File { path } => {
                let filename = path
                    .as_ref()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_default();
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n\
                         Content-Type: application/octet-stream\r\n\r\n",
                        escape_quotes(name),
                        escape_quotes(&filename)
                    )
                    .as_bytes(),
                );
                if let Some(p) = path {
                    files.push((name.clone(), p.clone()));
                }
            }
        }
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    (body, files)
}

/// RFC 7578 §5.1: escape quotes and strip CR/LF from part names so a hostile field name
/// cannot inject extra headers into the body.
fn escape_quotes(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .map(|c| if c == '"' { '\u{2033}' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
    use super::*;
    use crate::inference::{Inference, InferenceSource};

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn text_field(id: u32, name: &str, value: &str) -> Field {
        let mut f = Field::new(
            FieldId(id),
            FieldKind::Text,
            Inference::new(name.to_string(), InferenceSource::ExplicitLabel),
        );
        f.name = Some(name.to_string());
        f.state = FieldState::text(value);
        f
    }

    fn form_with(fields: Vec<Field>) -> Form {
        let mut f = Form::new(FormId(0), url("https://example.test/submit"));
        f.method = FormMethod::Post;
        f.fields = fields;
        f
    }

    #[test]
    fn hidden_fields_are_resubmitted_verbatim() {
        // This is the CSRF-token case. Omit it and every authenticated POST 403s.
        let mut hidden = Field::new(
            FieldId(0),
            FieldKind::Hidden,
            Inference::fallback("Hidden field".into()),
        );
        hidden.name = Some("csrf_token".into());
        hidden.state = FieldState::text("a/b+c=d&e");
        let form = form_with(vec![hidden, text_field(1, "q", "hello")]);
        let req = form.build_request(None);
        assert_eq!(req.body_string(), "csrf_token=a%2Fb%2Bc%3Dd%26e&q=hello");
    }

    #[test]
    fn unchecked_checkbox_is_absent_not_false() {
        let mut cb = Field::new(
            FieldId(0),
            FieldKind::Checkbox,
            Inference::fallback("Opt".into()),
        );
        cb.name = Some("subscribe".into());
        cb.state = FieldState::Toggle {
            checked: false,
            value: "yes".into(),
        };
        let form = form_with(vec![cb, text_field(1, "email", "a@b.c")]);
        assert_eq!(form.build_request(None).body_string(), "email=a%40b.c");
    }

    #[test]
    fn checked_checkbox_submits_its_value() {
        let mut cb = Field::new(
            FieldId(0),
            FieldKind::Checkbox,
            Inference::fallback("Opt".into()),
        );
        cb.name = Some("subscribe".into());
        cb.state = FieldState::Toggle {
            checked: true,
            value: "yes".into(),
        };
        assert_eq!(
            form_with(vec![cb]).build_request(None).body_string(),
            "subscribe=yes"
        );
    }

    #[test]
    fn radio_group_submits_exactly_one_value() {
        let mut r = Field::new(
            FieldId(0),
            FieldKind::Radio,
            Inference::fallback("Size".into()),
        );
        r.name = Some("size".into());
        r.options = vec![
            ChoiceOption::new("s", "Small"),
            ChoiceOption::new("m", "Medium"),
            ChoiceOption::new("l", "Large"),
        ];
        r.state = FieldState::Choice { selected: vec![1] };
        assert_eq!(
            form_with(vec![r]).build_request(None).body_string(),
            "size=m"
        );
    }

    #[test]
    fn select_multiple_submits_repeated_keys() {
        let mut s = Field::new(
            FieldId(0),
            FieldKind::Select,
            Inference::fallback("Tags".into()),
        );
        s.name = Some("tag".into());
        s.multiple = true;
        s.options = vec![
            ChoiceOption::new("a", "A"),
            ChoiceOption::new("b", "B"),
            ChoiceOption::new("c", "C"),
        ];
        s.state = FieldState::Choice {
            selected: vec![0, 2],
        };
        assert_eq!(
            form_with(vec![s]).build_request(None).body_string(),
            "tag=a&tag=c"
        );
    }

    #[test]
    fn disabled_excluded_readonly_included() {
        let mut d = text_field(0, "disabled_one", "x");
        d.disabled = true;
        let mut r = text_field(1, "readonly_one", "y");
        r.readonly = true;
        assert_eq!(
            form_with(vec![d, r]).build_request(None).body_string(),
            "readonly_one=y"
        );
    }

    #[test]
    fn only_the_activated_submit_button_contributes() {
        let mut save = Field::new(
            FieldId(10),
            FieldKind::Submit,
            Inference::fallback("Save".into()),
        );
        save.name = Some("action".into());
        let mut delete = Field::new(
            FieldId(11),
            FieldKind::Submit,
            Inference::fallback("Delete".into()),
        );
        delete.name = Some("action".into());

        let mut form = form_with(vec![text_field(0, "id", "7"), save, delete]);
        form.submits = vec![
            SubmitButton {
                name: Some("action".into()),
                value: Some("save".into()),
                ..SubmitButton::new(FieldId(10), "Save")
            },
            SubmitButton {
                name: Some("action".into()),
                value: Some("delete".into()),
                ..SubmitButton::new(FieldId(11), "Delete")
            },
        ];

        assert_eq!(
            form.build_request(Some(FieldId(11))).body_string(),
            "id=7&action=delete"
        );
        // Exactly one `action=` pair, never both.
        assert_eq!(
            form.build_request(Some(FieldId(10))).body_string(),
            "id=7&action=save"
        );
    }

    #[test]
    fn enter_in_a_field_activates_the_first_submit_button() {
        let mut b = Field::new(
            FieldId(9),
            FieldKind::Submit,
            Inference::fallback("Go".into()),
        );
        b.name = Some("go".into());
        let mut form = form_with(vec![text_field(0, "q", "x"), b]);
        form.submits = vec![SubmitButton {
            name: Some("go".into()),
            value: Some("1".into()),
            ..SubmitButton::new(FieldId(9), "Go")
        }];
        assert_eq!(form.build_request(None).body_string(), "q=x&go=1");
    }

    #[test]
    fn formaction_and_formmethod_override_the_form() {
        let mut form = form_with(vec![text_field(0, "q", "x")]);
        form.method = FormMethod::Post;
        form.submits = vec![SubmitButton {
            form_action: Some(url("https://other.test/search")),
            form_method: Some(FormMethod::Get),
            ..SubmitButton::new(FieldId(9), "Search elsewhere")
        }];
        let req = form.build_request(Some(FieldId(9)));
        assert_eq!(req.method, FormMethod::Get);
        assert_eq!(req.url.as_str(), "https://other.test/search?q=x");
        assert!(req.body.is_none());
    }

    #[test]
    fn get_replaces_the_query_string_rather_than_appending() {
        let mut form = Form::new(FormId(0), url("https://example.test/s?page=3&stale=1#frag"));
        form.method = FormMethod::Get;
        form.fields = vec![text_field(0, "q", "rust")];
        let req = form.build_request(None);
        assert_eq!(req.url.as_str(), "https://example.test/s?q=rust");
        assert!(req.url.fragment().is_none());
    }

    #[test]
    fn field_order_follows_the_document() {
        let form = form_with(vec![
            text_field(0, "z", "1"),
            text_field(1, "a", "2"),
            text_field(2, "m", "3"),
        ]);
        assert_eq!(form.build_request(None).body_string(), "z=1&a=2&m=3");
    }

    #[test]
    fn multipart_encodes_files_and_text() {
        let mut file = Field::new(
            FieldId(1),
            FieldKind::File,
            Inference::fallback("CV".into()),
        );
        file.name = Some("cv".into());
        file.state = FieldState::Files {
            paths: vec![PathBuf::from("/tmp/resume.pdf")],
        };
        let mut form = form_with(vec![text_field(0, "name", "Ada"), file]);
        form.enctype = Encoding::Multipart;
        let req = form.build_request(None);
        let body = req.body_string();
        assert!(req
            .content_type
            .as_deref()
            .unwrap()
            .starts_with("multipart/form-data; boundary="));
        assert!(body.contains("Content-Disposition: form-data; name=\"name\"\r\n\r\nAda"));
        assert!(body.contains("filename=\"resume.pdf\""));
        assert_eq!(req.files.len(), 1);
        assert_eq!(req.files[0].0, "cv");
    }

    #[test]
    fn multipart_part_names_cannot_inject_headers() {
        let mut f = text_field(0, "a\r\nX-Injected: 1", "v");
        f.name = Some("a\r\nX-Injected: 1".into());
        let mut form = form_with(vec![f]);
        form.enctype = Encoding::Multipart;
        assert!(!form
            .build_request(None)
            .body_string()
            .contains("X-Injected: 1\r\n\r\n"));
    }

    #[test]
    fn unnamed_fields_are_not_submitted() {
        let mut f = text_field(0, "x", "v");
        f.name = None;
        assert!(form_with(vec![f])
            .build_request(None)
            .body_string()
            .is_empty());
    }

    #[test]
    fn passwords_are_masked_for_display() {
        let mut p = Field::new(
            FieldId(0),
            FieldKind::Password,
            Inference::fallback("Password".into()),
        );
        p.state = FieldState::text("hunter2");
        assert_eq!(p.display_value(), "•••••••");
        assert!(!p.display_value().contains("hunter2"));
    }

    #[test]
    fn urlencoding_matches_the_form_spec() {
        let pairs = vec![("a b".to_string(), "c+d/e".to_string())];
        assert_eq!(urlencode_pairs(&pairs), "a+b=c%2Bd%2Fe");
    }

    #[test]
    fn reset_restores_initial_values() {
        let mut f = text_field(0, "q", "original");
        f.initial = FieldState::text("original");
        f.state = FieldState::text("edited");
        f.reset();
        assert_eq!(f.display_value(), "original");
    }
}
