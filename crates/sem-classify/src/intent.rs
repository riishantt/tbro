//! Form intent inference (§13.2).
//!
//! Signals, in precedence order: submit button text → action URL path → field-kind
//! signature → enclosing heading.
//!
//! **The keyword tables are multilingual by requirement, not by courtesy.** The target
//! site set includes Chinese, Hindi, Spanish, and Arabic properties, and a form whose
//! button reads 登录 is a login form. An English-only table would classify every
//! non-English login page as `Unknown`, which is the same as not having the feature.

use sem_core::{FieldKind, Form, FormIntent, Inference, InferenceSource, ScoreCard};

/// One intent's keyword table, across every language we support.
struct IntentWords {
    intent: FormIntent,
    /// Words in submit buttons and headings.
    words: &'static [&'static str],
    /// Path fragments in the action URL.
    paths: &'static [&'static str],
}

/// The tables. English, Hindi, Chinese, Spanish, and Arabic at minimum (§13.2), plus
/// French, German, Portuguese, Russian, and Japanese where the words are common.
static TABLES: &[IntentWords] = &[
    IntentWords {
        intent: FormIntent::Login,
        words: &[
            "sign in",
            "signin",
            "log in",
            "login",
            "logon",
            "log on",
            "continue with",
            "authenticate",
            "enter",
            "लॉग इन",
            "लॉगिन",
            "साइन इन",
            "प्रवेश",
            "登录",
            "登入",
            "登陆",
            "ログイン",
            "로그인",
            "iniciar sesión",
            "iniciar sesion",
            "ingresar",
            "acceder",
            "entrar",
            "تسجيل الدخول",
            "دخول",
            "تسجيل دخول",
            "connexion",
            "se connecter",
            "anmelden",
            "einloggen",
            "войти",
            "вход",
        ],
        paths: &[
            "/login",
            "/signin",
            "/sign-in",
            "/session",
            "/auth",
            "/oauth",
            "/sso",
            "/account/login",
        ],
    },
    IntentWords {
        intent: FormIntent::Registration,
        words: &[
            "sign up",
            "signup",
            "register",
            "create account",
            "join",
            "get started free",
            "साइन अप",
            "पंजीकरण",
            "खाता बनाएं",
            "注册",
            "註冊",
            "新規登録",
            "회원가입",
            "registrarse",
            "crear cuenta",
            "regístrate",
            "registrate",
            "إنشاء حساب",
            "تسجيل",
            "اشتراك",
            "s'inscrire",
            "inscription",
            "registrieren",
            "konto erstellen",
            "регистрация",
            "зарегистрироваться",
            "criar conta",
        ],
        paths: &[
            "/register",
            "/signup",
            "/sign-up",
            "/join",
            "/create-account",
            "/registration",
        ],
    },
    IntentWords {
        intent: FormIntent::Search,
        words: &[
            "search",
            "find",
            "go",
            "query",
            "look up",
            "खोज",
            "खोजें",
            "ढूंढें",
            "搜索",
            "搜尋",
            "検索",
            "検索する",
            "검색",
            "buscar",
            "búsqueda",
            "busqueda",
            "بحث",
            "ابحث",
            "البحث",
            "rechercher",
            "recherche",
            "suchen",
            "suche",
            "поиск",
            "искать",
            "pesquisar",
        ],
        paths: &[
            "/search",
            "/find",
            "/s",
            "/results",
            "/query",
            "/suche",
            "/busqueda",
        ],
    },
    IntentWords {
        intent: FormIntent::Newsletter,
        words: &[
            "subscribe",
            "newsletter",
            "sign up for updates",
            "get updates",
            "notify me",
            "join the list",
            "stay updated",
            "सदस्यता",
            "सब्सक्राइब",
            "समाचार पत्र",
            "订阅",
            "訂閱",
            "購読",
            "구독",
            "suscribirse",
            "suscríbete",
            "boletín",
            "newsletter",
            "اشترك",
            "النشرة",
            "النشرة الإخبارية",
            "s'abonner",
            "abonnieren",
            "подписаться",
            "рассылка",
            "inscrever",
        ],
        paths: &[
            "/subscribe",
            "/newsletter",
            "/signup/newsletter",
            "/mailing-list",
            "/updates",
        ],
    },
    IntentWords {
        intent: FormIntent::Comment,
        words: &[
            // Deliberately excludes the bare verbs "post" and "send": both appear on
            // contact, newsletter, and checkout buttons just as often, and a generic verb
            // that matches four intents is worse than no keyword at all.
            "post comment",
            "comment",
            "reply",
            "submit comment",
            "add comment",
            "discuss",
            "टिप्पणी",
            "जवाब दें",
            "उत्तर",
            "评论",
            "回复",
            "留言",
            "コメント",
            "返信",
            "댓글",
            "comentar",
            "comentario",
            "responder",
            "publicar",
            "تعليق",
            "علق",
            "رد",
            "commenter",
            "répondre",
            "kommentieren",
            "antworten",
            "комментарий",
            "ответить",
        ],
        paths: &["/comment", "/comments", "/reply", "/post", "/discuss"],
    },
    IntentWords {
        intent: FormIntent::Checkout,
        words: &[
            "checkout",
            "check out",
            "place order",
            "pay now",
            "buy now",
            "purchase",
            "complete order",
            "proceed to payment",
            "add to cart",
            "order now",
            "चेकआउट",
            "ऑर्डर करें",
            "खरीदें",
            "भुगतान",
            "结账",
            "结算",
            "立即购买",
            "下单",
            "支付",
            "購入",
            "결제",
            "pagar",
            "finalizar compra",
            "realizar pedido",
            "comprar ahora",
            "الدفع",
            "إتمام الشراء",
            "اشتري الآن",
            "commander",
            "payer",
            "zur kasse",
            "bezahlen",
            "оформить заказ",
            "оплатить",
        ],
        paths: &[
            "/checkout",
            "/cart",
            "/order",
            "/payment",
            "/pay",
            "/basket",
            "/purchase",
        ],
    },
    IntentWords {
        intent: FormIntent::Filter,
        words: &[
            "filter",
            "apply filters",
            "apply",
            "refine",
            "sort",
            "update results",
            "फ़िल्टर",
            "छांटें",
            "लागू करें",
            "筛选",
            "篩選",
            "过滤",
            "排序",
            "絞り込み",
            "필터",
            "filtrar",
            "aplicar",
            "ordenar",
            "refinar",
            "تصفية",
            "فرز",
            "تطبيق",
            "filtrer",
            "trier",
            "filtern",
            "sortieren",
            "фильтр",
            "сортировка",
        ],
        paths: &["/filter", "/refine", "/facet", "/browse"],
    },
    IntentWords {
        intent: FormIntent::Contact,
        words: &[
            "contact",
            "contact us",
            "send message",
            "get in touch",
            "message us",
            "request a demo",
            "enquire",
            "inquiry",
            "संपर्क",
            "संदेश भेजें",
            "हमसे संपर्क करें",
            "联系",
            "联系我们",
            "聯絡我們",
            "お問い合わせ",
            "문의",
            "contacto",
            "contáctanos",
            "enviar mensaje",
            "escríbenos",
            "اتصل بنا",
            "تواصل معنا",
            "أرسل رسالة",
            "contactez-nous",
            "kontakt",
            "nachricht senden",
            "связаться",
            "контакты",
        ],
        paths: &[
            "/contact",
            "/contact-us",
            "/support",
            "/enquiry",
            "/feedback",
            "/help/contact",
        ],
    },
];

/// Infer what a form is for.
///
/// Returns the intent, its confidence, and the score breakdown for the debug view.
#[must_use]
pub fn infer_intent(form: &Form) -> (Inference<FormIntent>, ScoreCard) {
    let mut card = ScoreCard::new();
    let mut best: Option<(FormIntent, f32, InferenceSource)> = None;

    let button_text = form
        .submits
        .iter()
        .map(|b| b.label.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let action_path = form.action.path().to_ascii_lowercase();
    let form_name = form.name.clone().unwrap_or_default().to_ascii_lowercase();
    let field_names = form
        .fields
        .iter()
        .filter_map(|f| f.name.as_deref())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let labels = form
        .visible_fields()
        .map(|f| f.label.value.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let heading = form.label.value.to_lowercase();

    for table in TABLES {
        let mut score = 0.0f32;
        let mut source = InferenceSource::Heuristic;

        // 1. Submit button text — the strongest signal, because it is what the author
        //    tells the *user* the form does.
        if table.words.iter().any(|w| contains_word(&button_text, w)) {
            score += 0.55;
            source = InferenceSource::SubmitButton;
        }
        // 2. Action URL path.
        if table.paths.iter().any(|p| action_path.contains(p)) {
            score += 0.3;
            if source == InferenceSource::Heuristic {
                source = InferenceSource::FormAction;
            }
        }
        // 3. Form name and field names.
        if table.words.iter().any(|w| contains_word(&form_name, w))
            || table
                .paths
                .iter()
                .any(|p| form_name.contains(p.trim_start_matches('/')))
        {
            score += 0.15;
        }
        if table.words.iter().any(|w| contains_word(&field_names, w)) {
            score += 0.1;
        }
        // 4. Enclosing heading and field labels.
        if table.words.iter().any(|w| contains_word(&heading, w)) {
            score += 0.2;
            if source == InferenceSource::Heuristic {
                source = InferenceSource::EnclosingHeading;
            }
        }
        if table.words.iter().any(|w| contains_word(&labels, w)) {
            score += 0.1;
        }

        if score > 0.0 {
            card.add(format!("{:?} keywords", table.intent), score);
        }
        if best.is_none_or(|(_, b, _)| score > b) && score > 0.0 {
            best = Some((table.intent, score, source));
        }
    }

    // 5. Field-kind signature. Structural, language-independent, and decisive when the
    //    text signals are absent — which is exactly the case on a minimal login form.
    let structural = field_signature(form, &mut card);
    if let Some((intent, score)) = structural {
        let structure_wins = best.is_none_or(|(_, current, _)| score > current);
        if structure_wins {
            best = Some((intent, score, InferenceSource::Heuristic));
        } else if let Some((best_intent, best_score, best_source)) = best {
            // Agreement between an independent structural signal and the keywords is
            // strong evidence; disagreement is a reason to be less sure.
            if best_intent == intent {
                best = Some((best_intent, (best_score + 0.25).min(1.0), best_source));
                card.add("structure agrees with keywords", 0.25);
            } else {
                best = Some((best_intent, best_score * 0.8, best_source));
                card.add("structure disagrees with keywords", -0.2);
            }
        }
    }

    match best {
        Some((intent, score, source)) => (
            Inference::with_confidence(intent, source, score.min(0.99)),
            card,
        ),
        None => (Inference::fallback(FormIntent::Unknown), card),
    }
}

/// Match a keyword at word boundaries for space-delimited scripts, and by substring for
/// scripts that do not use spaces.
///
/// `contains("search")` must not fire on "research", but `contains("登录")` has to work
/// inside a run of Han characters where there are no boundaries to find.
fn contains_word(haystack: &str, needle: &str) -> bool {
    if haystack.is_empty() || needle.is_empty() {
        return false;
    }
    if needle.chars().any(is_unspaced_script) {
        return haystack.contains(needle);
    }
    let Some(pos) = haystack.find(needle) else {
        return false;
    };
    let before_ok = pos == 0
        || haystack[..pos]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_alphanumeric());
    let after = pos + needle.len();
    let after_ok = after >= haystack.len()
        || haystack[after..]
            .chars()
            .next()
            .is_some_and(|c| !c.is_alphanumeric());
    before_ok && after_ok
}

const fn is_unspaced_script(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}'
    )
}

/// Classify by the *shape* of the fields — language-independent evidence.
fn field_signature(form: &Form, card: &mut ScoreCard) -> Option<(FormIntent, f32)> {
    let visible: Vec<&sem_core::Field> = form.visible_fields().collect();
    let passwords = visible
        .iter()
        .filter(|f| f.kind == FieldKind::Password)
        .count();
    let emails = visible
        .iter()
        .filter(|f| {
            f.kind == FieldKind::Email
                || f.name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains("email"))
        })
        .count();
    let searches = visible
        .iter()
        .filter(|f| f.kind == FieldKind::Search)
        .count();
    let textareas = visible
        .iter()
        .filter(|f| f.kind == FieldKind::Textarea)
        .count();
    let choices = visible
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                FieldKind::Select | FieldKind::Checkbox | FieldKind::Radio
            )
        })
        .count();

    // Two password fields is a registration or password-change form, not a login.
    if passwords >= 2 {
        card.add("two password fields", 0.6);
        return Some((FormIntent::Registration, 0.6));
    }
    if passwords == 1 {
        // email + password with few other fields is the canonical login signature.
        let score = if visible.len() <= 4 { 0.75 } else { 0.45 };
        card.add("password field present", score);
        return Some((FormIntent::Login, score));
    }
    if searches == 1 && visible.len() <= 2 {
        card.add("single search field", 0.6);
        return Some((FormIntent::Search, 0.6));
    }
    if emails == 1 && visible.len() == 1 {
        // One email field and nothing else is a newsletter box.
        card.add("lone email field", 0.5);
        return Some((FormIntent::Newsletter, 0.5));
    }
    if textareas >= 1 && emails >= 1 {
        card.add("message and email", 0.45);
        return Some((FormIntent::Contact, 0.45));
    }
    if textareas == 1 && visible.len() <= 3 {
        card.add("lone message field", 0.35);
        return Some((FormIntent::Comment, 0.35));
    }
    if choices >= 3 && textareas == 0 && passwords == 0 {
        card.add("many choice fields", 0.4);
        return Some((FormIntent::Filter, 0.4));
    }
    None
}

/// Human label for a form group, combining the intent with its own heading.
#[must_use]
pub fn group_label(form: &Form, intent: FormIntent) -> String {
    if intent == FormIntent::Unknown {
        // Fall back to something descriptive rather than "Form".
        let visible = form.visible_field_count();
        return match visible {
            0 => "Actions".to_string(),
            1 => form
                .visible_fields()
                .next()
                .map_or_else(|| "Form".to_string(), |f| f.label.value.clone()),
            _ => form
                .submits
                .first()
                .map(|b| b.label.to_string())
                .filter(|s| !s.trim().is_empty() && s != "Submit")
                .unwrap_or_else(|| "Form".to_string()),
        };
    }
    intent.label().to_string()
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
    use sem_core::{
        Field, FieldId, FormId, Inference as Inf, InferenceSource as Src, SubmitButton,
    };
    use url::Url;

    fn form(action: &str, buttons: &[&str], fields: &[(FieldKind, &str)]) -> Form {
        let mut f = Form::new(FormId(0), Url::parse(action).unwrap());
        f.method = sem_core::FormMethod::Post;
        for (i, (kind, name)) in fields.iter().enumerate() {
            let mut field = Field::new(
                FieldId(i as u32),
                *kind,
                Inf::new((*name).to_string(), Src::ExplicitLabel),
            );
            field.name = Some((*name).to_string());
            f.fields.push(field);
        }
        for (i, b) in buttons.iter().enumerate() {
            f.submits
                .push(SubmitButton::new(FieldId(1000 + i as u32), *b));
        }
        f
    }

    fn intent_of(f: &Form) -> FormIntent {
        infer_intent(f).0.value
    }

    #[test]
    fn english_login_from_the_button() {
        let f = form(
            "https://a.test/session",
            &["Sign in"],
            &[
                (FieldKind::Email, "email"),
                (FieldKind::Password, "password"),
            ],
        );
        let (inf, _) = infer_intent(&f);
        assert_eq!(inf.value, FormIntent::Login);
        assert!(inf.confidence > 0.7, "got {}", inf.confidence);
    }

    #[test]
    fn login_is_recognised_in_every_required_language() {
        // §13.2: the target sites are not all English.
        for button in [
            "Sign in",
            "लॉग इन",
            "登录",
            "Iniciar sesión",
            "تسجيل الدخول",
        ] {
            let f = form(
                "https://a.test/x",
                &[button],
                &[(FieldKind::Text, "u"), (FieldKind::Password, "p")],
            );
            assert_eq!(intent_of(&f), FormIntent::Login, "button {button:?}");
        }
    }

    #[test]
    fn search_is_recognised_in_every_required_language() {
        for button in ["Search", "खोजें", "搜索", "Buscar", "بحث"] {
            let f = form("https://a.test/s", &[button], &[(FieldKind::Search, "q")]);
            assert_eq!(intent_of(&f), FormIntent::Search, "button {button:?}");
        }
    }

    #[test]
    fn checkout_is_recognised_in_every_required_language() {
        for button in [
            "Place order",
            "ऑर्डर करें",
            "立即购买",
            "Finalizar compra",
            "إتمام الشراء",
        ] {
            let f = form(
                "https://a.test/x",
                &[button],
                &[(FieldKind::Text, "address"), (FieldKind::Text, "card")],
            );
            assert_eq!(intent_of(&f), FormIntent::Checkout, "button {button:?}");
        }
    }

    #[test]
    fn newsletter_is_recognised_in_every_required_language() {
        for button in ["Subscribe", "सब्सक्राइब", "订阅", "Suscribirse", "اشترك"]
        {
            let f = form(
                "https://a.test/x",
                &[button],
                &[(FieldKind::Email, "email")],
            );
            assert_eq!(intent_of(&f), FormIntent::Newsletter, "button {button:?}");
        }
    }

    #[test]
    fn structure_alone_identifies_a_login_with_no_readable_button() {
        // A button reading "→" carries no keyword at all.
        let f = form(
            "https://a.test/x",
            &["→"],
            &[
                (FieldKind::Email, "email"),
                (FieldKind::Password, "password"),
            ],
        );
        assert_eq!(intent_of(&f), FormIntent::Login);
    }

    #[test]
    fn two_password_fields_is_registration_not_login() {
        let f = form(
            "https://a.test/x",
            &["Continue"],
            &[
                (FieldKind::Email, "email"),
                (FieldKind::Password, "password"),
                (FieldKind::Password, "password_confirm"),
            ],
        );
        assert_eq!(intent_of(&f), FormIntent::Registration);
    }

    #[test]
    fn action_url_is_used_when_the_button_is_silent() {
        let f = form(
            "https://a.test/account/login",
            &[""],
            &[(FieldKind::Text, "u")],
        );
        let (inf, _) = infer_intent(&f);
        assert_eq!(inf.value, FormIntent::Login);
        assert_eq!(inf.source, InferenceSource::FormAction);
    }

    #[test]
    fn agreement_between_keywords_and_structure_raises_confidence() {
        let agreeing = form(
            "https://a.test/login",
            &["Sign in"],
            &[
                (FieldKind::Email, "email"),
                (FieldKind::Password, "password"),
            ],
        );
        let keywords_only = form(
            "https://a.test/login",
            &["Sign in"],
            &[(FieldKind::Text, "u")],
        );
        assert!(infer_intent(&agreeing).0.confidence > infer_intent(&keywords_only).0.confidence);
    }

    #[test]
    fn word_boundaries_prevent_false_positives() {
        // "research" must not match "search".
        assert!(!contains_word("research topics", "search"));
        assert!(contains_word("site search box", "search"));
        assert!(contains_word("search", "search"));
        // CJK has no boundaries to find, so substring matching is correct there.
        assert!(contains_word("请点击登录按钮", "登录"));
    }

    #[test]
    fn an_unclassifiable_form_says_so() {
        let f = form(
            "https://a.test/x",
            &["Zorp"],
            &[
                (FieldKind::Text, "alpha"),
                (FieldKind::Text, "beta"),
                (FieldKind::Text, "gamma"),
            ],
        );
        let (inf, _) = infer_intent(&f);
        assert_eq!(inf.value, FormIntent::Unknown);
        assert!(inf.is_low_confidence());
    }

    #[test]
    fn contact_forms_are_recognised_by_shape() {
        let f = form(
            "https://a.test/x",
            &["Send"],
            &[
                (FieldKind::Email, "email"),
                (FieldKind::Textarea, "message"),
            ],
        );
        assert_eq!(intent_of(&f), FormIntent::Contact);
    }

    #[test]
    fn filter_forms_are_recognised_by_many_choices() {
        let f = form(
            "https://a.test/browse",
            &["Apply"],
            &[
                (FieldKind::Select, "brand"),
                (FieldKind::Select, "size"),
                (FieldKind::Checkbox, "in_stock"),
                (FieldKind::Checkbox, "on_sale"),
            ],
        );
        assert_eq!(intent_of(&f), FormIntent::Filter);
    }

    #[test]
    fn the_score_card_explains_the_decision() {
        let f = form(
            "https://a.test/login",
            &["Sign in"],
            &[(FieldKind::Email, "e"), (FieldKind::Password, "p")],
        );
        let (_, card) = infer_intent(&f);
        assert!(!card.entries.is_empty());
        assert!(card.ranked()[0].weight.abs() > 0.0);
    }

    #[test]
    fn group_labels_are_never_generic_when_avoidable() {
        let f = form(
            "https://a.test/login",
            &["Sign in"],
            &[(FieldKind::Password, "p")],
        );
        assert_eq!(group_label(&f, FormIntent::Login), "Login");

        let unknown = form(
            "https://a.test/x",
            &["Zorp"],
            &[(FieldKind::Text, "a"), (FieldKind::Text, "b")],
        );
        assert_eq!(group_label(&unknown, FormIntent::Unknown), "Zorp");
    }

    #[test]
    fn login_expands_by_default_and_others_do_not() {
        assert!(FormIntent::Login.expanded_by_default());
        for i in [
            FormIntent::Search,
            FormIntent::Newsletter,
            FormIntent::Comment,
            FormIntent::Filter,
            FormIntent::Checkout,
            FormIntent::Contact,
            FormIntent::Registration,
            FormIntent::Unknown,
        ] {
            assert!(!i.expanded_by_default(), "{i:?}");
        }
    }
}
