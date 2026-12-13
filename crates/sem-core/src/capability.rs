//! Honest reporting about what we could and could not do with a page (§17).
//!
//! Principle 4 of the brief — *honesty over illusion* — lives here. Nothing in this module
//! is ever suppressed by the UI.

use crate::safetext::SafeText;
use serde::{Deserialize, Serialize};

/// Overall page state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageStatus {
    Loading,
    #[default]
    Complete,
    /// Rendered, but we know something is missing.
    Partial,
    JavaScriptRequired,
    LoginRequired,
    PaywallDetected,
    NetworkError,
    UnsupportedContent,
    /// Served from the offline store with no network.
    Offline,
    /// Blocked by the content filter or a scheme allowlist.
    Blocked,
}

impl PageStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Loading => "Loading",
            Self::Complete => "Loaded",
            Self::Partial => "Partial",
            Self::JavaScriptRequired => "JavaScript required",
            Self::LoginRequired => "Login required",
            Self::PaywallDetected => "Paywall",
            Self::NetworkError => "Network error",
            Self::UnsupportedContent => "Unsupported",
            Self::Offline => "Offline copy",
            Self::Blocked => "Blocked",
        }
    }

    /// True when the user should be told something is wrong, in a warning style.
    #[must_use]
    pub const fn is_problem(self) -> bool {
        !matches!(self, Self::Complete | Self::Loading | Self::Offline)
    }

    #[must_use]
    pub const fn explain(self) -> &'static str {
        match self {
            Self::Loading => "The page is still being fetched.",
            Self::Complete => "The page was fetched and represented in full.",
            Self::Partial => {
                "Some of the page could not be represented. See the notes below for what is missing."
            }
            Self::JavaScriptRequired => {
                "This page builds its content with JavaScript, which this browser does not run. \
                 Only the static markup is shown. Press o to open it in your graphical browser."
            }
            Self::LoginRequired => {
                "The server returned content only available to signed-in users. \
                 A login form, if one was found, is expanded in the right pane."
            }
            Self::PaywallDetected => {
                "The page marks its content as not freely accessible. This browser does not \
                 circumvent paywalls; only the free portion is shown."
            }
            Self::NetworkError => "The request did not complete. See the error page for the cause.",
            Self::UnsupportedContent => {
                "The content type is not one this browser can represent. \
                 Press d to download it, or o to open it externally."
            }
            Self::Offline => "This is a saved copy. No network request was made.",
            Self::Blocked => "The request was stopped before it was sent.",
        }
    }
}

/// How far our authentication support actually goes for this page (§14.3).
///
/// This enum exists so the browser never presents a login form that cannot succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthSupport {
    /// A plain form POST. This we can do.
    FormSupported,
    /// The login flow redirects to an identity provider. We cannot follow it.
    OAuthRedirect,
    CaptchaBlocked,
    TwoFactorRequired,
    /// The form is constructed by JavaScript; the static markup has no usable fields.
    JsLoginWidget,
    #[default]
    Unknown,
}

impl AuthSupport {
    #[must_use]
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::FormSupported)
    }

    #[must_use]
    pub const fn explain(self) -> &'static str {
        match self {
            Self::FormSupported => {
                "This site uses a plain form login, which this browser supports. \
                 The session is kept in its own cookie jar and survives a restart."
            }
            Self::OAuthRedirect => {
                "Signing in here goes through an external identity provider (OAuth/SSO), \
                 a redirect chain this browser cannot complete. Press o to sign in externally. \
                 Note that cookies obtained there are not imported back: that isolation is \
                 deliberate, not a defect."
            }
            Self::CaptchaBlocked => {
                "A CAPTCHA stands between you and this page. This browser cannot solve it. \
                 Press o to continue in your graphical browser."
            }
            Self::TwoFactorRequired => {
                "This site requires a second factor that this browser cannot present."
            }
            Self::JsLoginWidget => {
                "The sign-in form on this page is built by JavaScript. The static markup \
                 contains no usable fields, so no form is shown. Press o to sign in externally."
            }
            Self::Unknown => "No sign-in requirement was detected on this page.",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FormSupported => "form login",
            Self::OAuthRedirect => "OAuth/SSO",
            Self::CaptchaBlocked => "CAPTCHA",
            Self::TwoFactorRequired => "2FA",
            Self::JsLoginWidget => "JS login",
            Self::Unknown => "unknown",
        }
    }
}

/// A single honest note about the page, with a stable code so the UI can explain it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub code: NoteCode,
    pub detail: SafeText,
}

impl Note {
    #[must_use]
    pub fn new(code: NoteCode, detail: impl AsRef<str>) -> Self {
        Self {
            code,
            detail: SafeText::sanitize(detail),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteCode {
    JsDetected,
    ContentTruncated,
    InfiniteScroll,
    SanitizerRemoval,
    DomLimitHit,
    DepthLimitHit,
    ResponseTruncated,
    ImageUnsupported,
    ImageTooLarge,
    PdfSimplified,
    PdfScanned,
    EncodingGuessed,
    MixedContent,
    HomographDomain,
    RedirectLoop,
    FeedAvailable,
    ExtractionFallback,
    Other,
}

impl NoteCode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::JsDetected => "JavaScript required",
            Self::ContentTruncated => "content truncated",
            Self::InfiniteScroll => "more loads via JavaScript",
            Self::SanitizerRemoval => "escape sequences removed",
            Self::DomLimitHit => "DOM node limit reached",
            Self::DepthLimitHit => "DOM depth limit reached",
            Self::ResponseTruncated => "response size limit reached",
            Self::ImageUnsupported => "images unsupported by this terminal",
            Self::ImageTooLarge => "image exceeded decode limits",
            Self::PdfSimplified => "PDF layout simplified",
            Self::PdfScanned => "scanned PDF, no text layer",
            Self::EncodingGuessed => "character encoding guessed",
            Self::MixedContent => "mixed content",
            Self::HomographDomain => "lookalike domain",
            Self::RedirectLoop => "redirect loop",
            Self::FeedAvailable => "feed available",
            Self::ExtractionFallback => "extraction fell back",
            Self::Other => "note",
        }
    }
}

/// The full capability report for a page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityReport {
    pub js_required: bool,
    pub js_executed: bool,
    pub auth: AuthSupport,
    pub login_required: bool,
    pub paywall_detected: bool,
    pub content_truncated: bool,
    pub images_unsupported: bool,
    pub blocked_requests: u32,
    /// How much of the page we believe we represented, `0.0..=1.0`.
    pub extraction_confidence: f32,
    pub notes: Vec<Note>,
    /// Sanitizer findings, rolled up across the document.
    pub sanitize: crate::safetext::SanitizeReport,
}

impl Default for CapabilityReport {
    fn default() -> Self {
        Self {
            js_required: false,
            js_executed: false,
            auth: AuthSupport::Unknown,
            login_required: false,
            paywall_detected: false,
            content_truncated: false,
            images_unsupported: false,
            blocked_requests: 0,
            extraction_confidence: 1.0,
            notes: Vec::new(),
            sanitize: crate::safetext::SanitizeReport::default(),
        }
    }
}

impl CapabilityReport {
    pub fn note(&mut self, code: NoteCode, detail: impl AsRef<str>) {
        self.notes.push(Note::new(code, detail));
    }

    #[must_use]
    pub fn has(&self, code: NoteCode) -> bool {
        self.notes.iter().any(|n| n.code == code)
    }

    /// Compact flags for the status line, most important first.
    #[must_use]
    pub fn status_flags(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.login_required {
            v.push("login required".into());
        }
        if self.paywall_detected {
            v.push("paywall".into());
        }
        if self.js_required && !self.js_executed {
            v.push("JS required".into());
        }
        if self.content_truncated {
            v.push("truncated".into());
        }
        if self.blocked_requests > 0 {
            v.push(format!("{} blocked", self.blocked_requests));
        }
        if !self.sanitize.is_clean() {
            v.push(format!("{} escapes stripped", self.sanitize.total()));
        }
        if self.images_unsupported {
            v.push("images as text".into());
        }
        if self.extraction_confidence < 0.6 {
            v.push(format!(
                "extraction {:.0}%",
                self.extraction_confidence * 100.0
            ));
        }
        v
    }

    /// Status derived purely from capabilities, used when the network layer did not set
    /// something more specific.
    #[must_use]
    pub fn derived_status(&self) -> PageStatus {
        if self.paywall_detected {
            PageStatus::PaywallDetected
        } else if self.login_required {
            PageStatus::LoginRequired
        } else if self.js_required && !self.js_executed {
            PageStatus::JavaScriptRequired
        } else if self.content_truncated {
            PageStatus::Partial
        } else {
            PageStatus::Complete
        }
    }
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

    #[test]
    fn default_report_is_clean() {
        let r = CapabilityReport::default();
        assert!(r.status_flags().is_empty());
        assert_eq!(r.derived_status(), PageStatus::Complete);
    }

    #[test]
    fn paywall_outranks_js_in_derived_status() {
        let r = CapabilityReport {
            paywall_detected: true,
            js_required: true,
            ..CapabilityReport::default()
        };
        assert_eq!(r.derived_status(), PageStatus::PaywallDetected);
    }

    #[test]
    fn every_status_and_auth_explains_itself() {
        for s in [
            PageStatus::Loading,
            PageStatus::Complete,
            PageStatus::Partial,
            PageStatus::JavaScriptRequired,
            PageStatus::LoginRequired,
            PageStatus::PaywallDetected,
            PageStatus::NetworkError,
            PageStatus::UnsupportedContent,
            PageStatus::Offline,
            PageStatus::Blocked,
        ] {
            assert!(!s.explain().is_empty());
            assert!(!s.label().is_empty());
        }
        for a in [
            AuthSupport::FormSupported,
            AuthSupport::OAuthRedirect,
            AuthSupport::CaptchaBlocked,
            AuthSupport::TwoFactorRequired,
            AuthSupport::JsLoginWidget,
            AuthSupport::Unknown,
        ] {
            assert!(!a.explain().is_empty());
        }
    }

    #[test]
    fn only_form_login_is_supported() {
        assert!(AuthSupport::FormSupported.is_supported());
        assert!(!AuthSupport::OAuthRedirect.is_supported());
        assert!(!AuthSupport::JsLoginWidget.is_supported());
    }
}
