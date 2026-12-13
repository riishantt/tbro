//! Form extraction (§13).
//!
//! Produces `sem_core::Form` values complete enough that
//! [`Form::build_request`](sem_core::Form::build_request) can serialize a request the
//! server accepts. That means hidden fields verbatim, `formaction`/`formmethod` on
//! buttons, radio groups coalesced by name, and controls associated by the `form=`
//! attribute as well as by containment.
//!
//! Grouping is by **owning form**, never by screen position (§13.2). Intent inference
//! lives in `sem-classify`, which works from the extracted form and needs no DOM.

use crate::dom::{Dom, NodeRef, DOCUMENT};
use crate::labels::{infer_label, origin_hint};
use sem_core::{
    ChoiceOption, Encoding, Field, FieldKind, FieldState, Form, FormMethod, IdGen, Inference,
    SafeText, SubmitButton,
};
use std::collections::HashMap;
use url::Url;

/// One extracted form plus the DOM node it came from, so the tree walker can place a
/// `FormRef` at the right point in reading order.
#[derive(Debug)]
pub struct ExtractedForm {
    pub form: Form,
    pub node: NodeRef,
}

/// Extract every form in the document.
///
/// `base` is the already-resolved document base URL; relative actions resolve against it,
/// and a form with no `action` submits to the page itself.
#[must_use]
pub fn extract_forms(
    dom: &Dom,
    base: Option<&Url>,
    ids: &mut IdGen,
    max_forms: u16,
) -> Vec<ExtractedForm> {
    let form_nodes = dom.find_all_tags(DOCUMENT, "form");

    // Map every control to its owning form: the `form=` attribute wins over containment,
    // which is how a control outside `<form>` still submits with it.
    let mut owner: HashMap<NodeRef, Option<NodeRef>> = HashMap::new();
    let mut by_id: HashMap<&str, NodeRef> = HashMap::new();
    for f in &form_nodes {
        if let Some(id) = dom.node(*f).attr("id") {
            by_id.insert(id, *f);
        }
    }
    for r in dom.descendants(DOCUMENT) {
        if !is_control(dom, r) {
            continue;
        }
        let explicit = dom
            .node(r)
            .attr("form")
            .and_then(|id| by_id.get(id).copied());
        let containing = dom.closest(r, &["form"]).filter(|f| *f != r);
        owner.insert(r, explicit.or(containing));
    }

    let mut out = Vec::new();

    for form_node in form_nodes.iter().take(max_forms as usize) {
        let controls: Vec<NodeRef> = dom
            .descendants(DOCUMENT)
            .filter(|r| owner.get(r).copied().flatten() == Some(*form_node))
            .collect();
        out.push(build_form(dom, *form_node, &controls, base, ids));
    }

    // Controls that belong to no form at all still deserve to be usable — a lone search
    // box outside any `<form>` is common, and refusing to show it would be a worse
    // failure than submitting it to the page URL.
    let orphans: Vec<NodeRef> = dom
        .descendants(DOCUMENT)
        .filter(|r| {
            is_control(dom, *r)
                && owner.get(r).copied().flatten().is_none()
                && !dom.node(*r).is_element("button")
                && dom
                    .node(*r)
                    .attr("type")
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                    != Some("hidden")
        })
        .collect();
    if !orphans.is_empty() && out.len() < max_forms as usize {
        let mut synthetic = build_form(dom, DOCUMENT, &orphans, base, ids);
        // These controls have no owning `<form>`, so they are grouped together as a
        // convenience. Saying "loose controls" is clearer to a reader than the markup
        // detail that produced them.
        synthetic.form.origin_hint = Some("loose controls".into());
        synthetic.form.label = Inference::fallback("Controls".into());
        out.push(synthetic);
    }

    out
}

fn is_control(dom: &Dom, r: NodeRef) -> bool {
    dom.node(r)
        .tag()
        .is_some_and(|t| matches!(t.as_ref(), "input" | "select" | "textarea" | "button"))
}

fn build_form(
    dom: &Dom,
    form_node: NodeRef,
    controls: &[NodeRef],
    base: Option<&Url>,
    ids: &mut IdGen,
) -> ExtractedForm {
    let node = dom.node(form_node);
    let action = node
        .attr("action")
        .filter(|a| !a.trim().is_empty())
        .and_then(|a| resolve(base, a))
        .or_else(|| base.cloned())
        .unwrap_or_else(|| {
            // No base and no action: a placeholder that cannot be fetched but keeps the
            // form representable. `check_fetchable` refuses it later.
            Url::parse("tbro://form-without-action")
                .unwrap_or_else(|_| unreachable!("the literal tbro:// URL always parses"))
        });

    let mut form = Form::new(ids.form(), action);
    form.method = node
        .attr("method")
        .map_or(FormMethod::Get, FormMethod::parse);
    form.enctype = node
        .attr("enctype")
        .map_or(Encoding::UrlEncoded, Encoding::parse);
    form.name = node.attr("name").map(str::to_string);
    form.node_id = None;
    form.origin_hint = origin_hint(dom, form_node);

    // Radio inputs sharing a name become one `Choice` field, which is both correct on the
    // wire (one value per name) and far better in the UI than five separate rows.
    let mut radio_groups: HashMap<String, usize> = HashMap::new();

    for &c in controls {
        let cnode = dom.node(c);
        let Some(tag) = cnode.tag().map(std::string::ToString::to_string) else {
            continue;
        };

        match tag.as_str() {
            "input" => {
                let kind = FieldKind::parse(cnode.attr("type").unwrap_or("text"));
                if kind == FieldKind::Radio {
                    let name = cnode.attr("name").unwrap_or_default().to_string();
                    let value = cnode.attr("value").unwrap_or("on").to_string();
                    let opt_label = radio_option_label(dom, c, &value);
                    let checked = cnode.has_attr("checked");

                    if let Some(&idx) = radio_groups.get(&name) {
                        let field: &mut Field = &mut form.fields[idx];
                        field.options.push(ChoiceOption {
                            value,
                            label: SafeText::sanitize(opt_label).collapse_whitespace(),
                            disabled: cnode.has_attr("disabled"),
                            group: None,
                        });
                        if checked {
                            let last = field.options.len() - 1;
                            field.state = FieldState::Choice {
                                selected: vec![last],
                            };
                            field.initial = field.state.clone();
                        }
                        continue;
                    }

                    // First radio of a group: the group's label comes from its fieldset
                    // or preceding text, not from this one option.
                    let label = group_label(dom, c, &name);
                    let mut field = Field::new(ids.field(), FieldKind::Radio, label);
                    field.name = if name.is_empty() {
                        None
                    } else {
                        Some(name.clone())
                    };
                    field.options.push(ChoiceOption {
                        value,
                        label: SafeText::sanitize(opt_label).collapse_whitespace(),
                        disabled: cnode.has_attr("disabled"),
                        group: None,
                    });
                    field.state = FieldState::Choice {
                        selected: if checked { vec![0] } else { Vec::new() },
                    };
                    field.initial = field.state.clone();
                    field.disabled = cnode.has_attr("disabled");
                    field.required = cnode.has_attr("required");
                    field.origin_hint = origin_hint(dom, c);
                    radio_groups.insert(name, form.fields.len());
                    form.fields.push(field);
                    continue;
                }

                let mut field = make_input(dom, c, kind, ids);
                if kind.is_button() {
                    form.submits.push(make_submit(dom, c, &field, base));
                }
                field.origin_hint = origin_hint(dom, c);
                form.fields.push(field);
            }
            "textarea" => {
                let mut field = Field::new(
                    ids.field(),
                    FieldKind::Textarea,
                    infer_label(dom, c, FieldKind::Textarea),
                );
                field.name = cnode.attr("name").map(str::to_string);
                let value = dom.text_of(c);
                field.state = FieldState::text(value);
                field.initial = field.state.clone();
                field.required = cnode.has_attr("required");
                field.disabled = cnode.has_attr("disabled");
                field.readonly = cnode.has_attr("readonly");
                field.placeholder = cnode
                    .attr("placeholder")
                    .map(|p| SafeText::sanitize(p).collapse_whitespace());
                field.max_length = cnode.attr("maxlength").and_then(|v| v.parse().ok());
                field.origin_hint = origin_hint(dom, c);
                form.fields.push(field);
            }
            "select" => {
                let mut field = Field::new(
                    ids.field(),
                    FieldKind::Select,
                    infer_label(dom, c, FieldKind::Select),
                );
                field.name = cnode.attr("name").map(str::to_string);
                field.multiple = cnode.has_attr("multiple");
                field.disabled = cnode.has_attr("disabled");
                field.required = cnode.has_attr("required");
                field.origin_hint = origin_hint(dom, c);

                let mut selected = Vec::new();
                for opt in dom.descendants(c) {
                    let onode = dom.node(opt);
                    if !onode.is_element("option") {
                        continue;
                    }
                    let text = dom.collapsed_text(opt);
                    // Per HTML, a missing `value` means the option's text is the value.
                    let value = onode
                        .attr("value")
                        .map_or_else(|| text.clone(), str::to_string);
                    let group = dom
                        .closest(opt, &["optgroup"])
                        .and_then(|g| dom.node(g).attr("label").map(str::to_string))
                        .map(|l| SafeText::sanitize(l).collapse_whitespace());
                    if onode.has_attr("selected") {
                        selected.push(field.options.len());
                    }
                    field.options.push(ChoiceOption {
                        value,
                        label: SafeText::sanitize(text).collapse_whitespace(),
                        disabled: onode.has_attr("disabled"),
                        group,
                    });
                }
                // A single-select with nothing marked selected defaults to its first
                // enabled option, exactly as a browser would.
                if selected.is_empty() && !field.multiple {
                    if let Some(i) = field.options.iter().position(|o| !o.disabled) {
                        selected.push(i);
                    }
                }
                field.state = FieldState::Choice { selected };
                field.initial = field.state.clone();
                form.fields.push(field);
            }
            "button" => {
                let ty = cnode.attr("type").unwrap_or("submit").to_ascii_lowercase();
                let kind = match ty.as_str() {
                    "reset" => FieldKind::Reset,
                    "button" => FieldKind::Button,
                    _ => FieldKind::Submit,
                };
                let mut field = Field::new(ids.field(), kind, infer_label(dom, c, kind));
                field.name = cnode.attr("name").map(str::to_string);
                field.disabled = cnode.has_attr("disabled");
                let text = dom.collapsed_text(c);
                if !text.trim().is_empty() {
                    field.label = Inference::new(
                        text.trim().to_string(),
                        sem_core::InferenceSource::ExplicitLabel,
                    );
                }
                field.origin_hint = origin_hint(dom, c);
                if kind == FieldKind::Submit {
                    let mut btn = make_submit(dom, c, &field, base);
                    btn.value = cnode.attr("value").map(str::to_string);
                    form.submits.push(btn);
                }
                form.fields.push(field);
            }
            _ => {}
        }
    }

    // A form with no explicit submit button still submits on Enter. Synthesize one so
    // `build_request` has something to activate and the UI has something to show.
    if form.submits.is_empty() {
        let mut field = Field::new(
            ids.field(),
            FieldKind::Submit,
            Inference::fallback("Submit".into()),
        );
        field.name = None;
        let id = field.id;
        form.fields.push(field);
        form.submits.push(SubmitButton::new(id, "Submit"));
    }

    form.label = Inference::fallback("Form".into());
    ExtractedForm {
        form,
        node: form_node,
    }
}

fn make_input(dom: &Dom, c: NodeRef, kind: FieldKind, ids: &mut IdGen) -> Field {
    let cnode = dom.node(c);
    let label = if kind.is_button() {
        let text = cnode.attr("value").map_or_else(
            || match kind {
                FieldKind::Reset => "Reset".into(),
                _ => "Submit".into(),
            },
            str::to_string,
        );
        Inference::new(text, sem_core::InferenceSource::ExplicitLabel)
    } else if kind == FieldKind::Hidden {
        Inference::fallback(
            cnode
                .attr("name")
                .map_or_else(|| "Hidden field".to_string(), crate::labels::humanize),
        )
    } else {
        infer_label(dom, c, kind)
    };

    let mut field = Field::new(ids.field(), kind, label);
    field.name = cnode.attr("name").map(str::to_string);
    field.disabled = cnode.has_attr("disabled");
    field.readonly = cnode.has_attr("readonly");
    field.required = cnode.has_attr("required");
    field.multiple = cnode.has_attr("multiple");
    field.max_length = cnode.attr("maxlength").and_then(|v| v.parse().ok());
    field.autocomplete = cnode.attr("autocomplete").map(str::to_ascii_lowercase);
    field.placeholder = cnode
        .attr("placeholder")
        .map(|p| SafeText::sanitize(p).collapse_whitespace());

    let value = cnode.attr("value").unwrap_or_default().to_string();
    field.state = match kind {
        FieldKind::Checkbox => FieldState::Toggle {
            checked: cnode.has_attr("checked"),
            // An unnamed value defaults to "on", exactly as browsers submit it.
            value: if value.is_empty() { "on".into() } else { value },
        },
        FieldKind::File => FieldState::Files { paths: Vec::new() },
        k if k.is_button() => FieldState::Inert,
        _ => FieldState::text(value),
    };
    field.initial = field.state.clone();
    field
}

fn make_submit(dom: &Dom, c: NodeRef, field: &Field, base: Option<&Url>) -> SubmitButton {
    let cnode = dom.node(c);
    SubmitButton {
        field_id: field.id,
        label: SafeText::sanitize(&field.label.value).collapse_whitespace(),
        name: cnode.attr("name").map(str::to_string),
        value: cnode.attr("value").map(str::to_string),
        form_action: cnode.attr("formaction").and_then(|a| resolve(base, a)),
        form_method: cnode.attr("formmethod").map(FormMethod::parse),
        form_enctype: cnode.attr("formenctype").map(Encoding::parse),
        disabled: cnode.has_attr("disabled"),
    }
}

/// A radio option's own label: its `<label>`, or the text right after it.
fn radio_option_label(dom: &Dom, c: NodeRef, value: &str) -> String {
    let inf = infer_label(dom, c, FieldKind::Radio);
    if inf.source != sem_core::InferenceSource::Fallback
        && inf.source != sem_core::InferenceSource::NameAttribute
    {
        return inf.value;
    }
    if value.is_empty() {
        "Option".to_string()
    } else {
        crate::labels::humanize(value)
    }
}

/// The label for a radio *group*, which is the fieldset legend or the text before it,
/// never one option's own label.
fn group_label(dom: &Dom, c: NodeRef, name: &str) -> Inference<String> {
    if let Some(fs) = dom.closest(c, &["fieldset"]) {
        if let Some(legend) = dom.find_tag(fs, "legend") {
            let t = dom.collapsed_text(legend);
            if !t.trim().is_empty() {
                return Inference::new(
                    t.split_whitespace().collect::<Vec<_>>().join(" "),
                    sem_core::InferenceSource::EnclosingHeading,
                );
            }
        }
    }
    if name.is_empty() {
        Inference::with_confidence(
            "Choice field".into(),
            sem_core::InferenceSource::Fallback,
            0.25,
        )
    } else {
        Inference::new(
            crate::labels::humanize(name),
            sem_core::InferenceSource::NameAttribute,
        )
    }
}

fn resolve(base: Option<&Url>, href: &str) -> Option<Url> {
    match base {
        Some(b) => b.join(href).ok(),
        None => Url::parse(href).ok(),
    }
}

/// Disambiguate fields and forms that resolved to identical labels (§13.1).
///
/// Runs across the whole document because the collision is a document-level property: two
/// search boxes are only confusing when both are on screen.
pub fn disambiguate(forms: &mut [ExtractedForm]) {
    // Forms first.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for f in forms.iter() {
        *seen.entry(f.form.label.value.clone()).or_insert(0) += 1;
    }
    let dupes: Vec<String> = seen
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(k, _)| k.clone())
        .collect();

    // Two forms that share a label *and* a landmark still need telling apart, or the
    // inputs panel shows the same row twice and the user cannot pick. Number them in
    // document order, which is the order they appear on the page.
    let mut used: HashMap<String, usize> = HashMap::new();
    for f in forms.iter_mut() {
        if !dupes.contains(&f.form.label.value) {
            continue;
        }
        let key = format!(
            "{}|{}",
            f.form.label.value,
            f.form.origin_hint.clone().unwrap_or_default()
        );
        let seen_before = used.entry(key).or_insert(0);
        *seen_before += 1;
        match (&f.form.origin_hint, *seen_before) {
            (None, n) => f.form.origin_hint = Some(format!("{n}")),
            (Some(hint), n) if n > 1 => {
                f.form.origin_hint = Some(format!("{hint} {n}"));
            }
            _ => {}
        }
    }

    // Then fields, within each form and across forms.
    let mut field_labels: HashMap<String, usize> = HashMap::new();
    for f in forms.iter() {
        for field in f.form.visible_fields() {
            *field_labels.entry(field.label.value.clone()).or_insert(0) += 1;
        }
    }
    for f in forms.iter_mut() {
        let form_hint = f.form.origin_hint.clone();
        for field in &mut f.form.fields {
            if field.kind.is_hidden() || field.kind.is_button() {
                continue;
            }
            if field_labels.get(&field.label.value).copied().unwrap_or(0) > 1
                && field.origin_hint.is_none()
            {
                field.origin_hint.clone_from(&form_hint);
            }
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
    use crate::dom::parse;

    fn forms_of(html: &str) -> Vec<ExtractedForm> {
        let d = parse(html, 500_000, 512);
        let base = Url::parse("https://example.test/page").unwrap();
        let mut ids = IdGen::new();
        let mut f = extract_forms(&d, Some(&base), &mut ids, 200);
        disambiguate(&mut f);
        f
    }

    #[test]
    fn extracts_a_login_form_with_labels() {
        let f = forms_of(
            r#"<form method="post" action="/login">
                 <label for="e">Email</label><input id="e" type="email" name="email">
                 <label for="p">Password</label><input id="p" type="password" name="password">
                 <input type="hidden" name="csrf" value="tok123">
                 <button type="submit" name="do" value="login">Sign in</button>
               </form>"#,
        );
        assert_eq!(f.len(), 1);
        let form = &f[0].form;
        assert_eq!(form.method, FormMethod::Post);
        assert_eq!(form.action.as_str(), "https://example.test/login");
        assert!(form.has_password_field());
        assert!(form.has_email_field());
        assert_eq!(form.visible_field_count(), 2);

        // And the wire body is exactly right, hidden token included.
        let req = form.build_request(None);
        assert_eq!(req.body_string(), "email=&password=&csrf=tok123&do=login");
    }

    #[test]
    fn radio_groups_are_coalesced_into_one_field() {
        let f = forms_of(
            r#"<form method="post"><fieldset><legend>Size</legend>
                 <label><input type="radio" name="size" value="s">Small</label>
                 <label><input type="radio" name="size" value="m" checked>Medium</label>
                 <label><input type="radio" name="size" value="l">Large</label>
               </fieldset></form>"#,
        );
        let form = &f[0].form;
        let radios: Vec<&Field> = form
            .fields
            .iter()
            .filter(|x| x.kind == FieldKind::Radio)
            .collect();
        assert_eq!(radios.len(), 1, "three inputs, one logical field");
        assert_eq!(radios[0].options.len(), 3);
        assert_eq!(radios[0].label.value, "Size");
        assert_eq!(radios[0].display_value(), "Medium");
        assert_eq!(form.build_request(None).body_string(), "size=m");
    }

    #[test]
    fn select_options_and_defaults() {
        let f = forms_of(
            r#"<form><label for="c">Country</label>
               <select id="c" name="country">
                 <optgroup label="Europe"><option value="fr">France</option>
                 <option value="de" selected>Germany</option></optgroup>
               </select></form>"#,
        );
        let field = f[0]
            .form
            .fields
            .iter()
            .find(|x| x.kind == FieldKind::Select)
            .unwrap();
        assert_eq!(field.label.value, "Country");
        assert_eq!(field.options.len(), 2);
        assert_eq!(field.options[0].group.as_ref().unwrap().as_str(), "Europe");
        assert_eq!(field.display_value(), "Germany");
    }

    #[test]
    fn a_select_with_no_selection_defaults_to_its_first_option() {
        let f = forms_of(
            r#"<form method="post"><select name="x"><option value="a">A</option><option value="b">B</option></select></form>"#,
        );
        assert_eq!(f[0].form.build_request(None).body_string(), "x=a");
    }

    #[test]
    fn option_text_is_the_value_when_value_is_absent() {
        let f = forms_of(
            r#"<form method="post"><select name="x"><option>Blue</option></select></form>"#,
        );
        assert_eq!(f[0].form.build_request(None).body_string(), "x=Blue");
    }

    #[test]
    fn formaction_on_a_button_is_captured() {
        let f = forms_of(
            r#"<form action="/a" method="post"><input name="q" value="1">
               <button type="submit" formaction="/b" formmethod="get">Elsewhere</button></form>"#,
        );
        let form = &f[0].form;
        let btn = &form.submits[0];
        assert_eq!(
            btn.form_action.as_ref().unwrap().as_str(),
            "https://example.test/b"
        );
        assert_eq!(btn.form_method, Some(FormMethod::Get));
        let req = form.build_request(Some(btn.field_id));
        assert_eq!(req.url.as_str(), "https://example.test/b?q=1");
    }

    #[test]
    fn controls_outside_a_form_are_associated_by_the_form_attribute() {
        let f = forms_of(
            r#"<form id="f" action="/go" method="post"></form>
               <input form="f" name="outside" value="v">"#,
        );
        assert_eq!(f.len(), 1, "no synthetic form should appear");
        assert_eq!(f[0].form.build_request(None).body_string(), "outside=v");
    }

    #[test]
    fn orphan_controls_still_become_usable() {
        // A search box outside any form is common; refusing to show it is the worse bug.
        let f = forms_of(r#"<body><input type="search" name="q" aria-label="Search"></body>"#);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].form.origin_hint.as_deref(), Some("loose controls"));
        assert_eq!(f[0].form.visible_field_count(), 1);
    }

    #[test]
    fn missing_action_submits_to_the_page_itself() {
        let f = forms_of(r#"<form method="post"><input name="q"></form>"#);
        assert_eq!(f[0].form.action.as_str(), "https://example.test/page");
    }

    #[test]
    fn every_form_has_a_submit_even_without_a_button() {
        let f = forms_of(r#"<form action="/s"><input name="q"></form>"#);
        assert_eq!(f[0].form.submits.len(), 1);
        // The synthetic button contributes no name/value pair.
        assert_eq!(f[0].form.build_request(None).body_string(), "");
        assert_eq!(
            f[0].form.build_request(None).url.as_str(),
            "https://example.test/s?q="
        );
    }

    #[test]
    fn textarea_value_comes_from_its_text_content() {
        let f = forms_of(
            r#"<form><label for="c">Comment</label><textarea id="c" name="body">draft text</textarea></form>"#,
        );
        let field = f[0]
            .form
            .fields
            .iter()
            .find(|x| x.kind == FieldKind::Textarea)
            .unwrap();
        assert_eq!(field.label.value, "Comment");
        assert_eq!(field.display_value(), "draft text");
    }

    #[test]
    fn checkbox_default_value_is_on() {
        let f =
            forms_of(r#"<form method="post"><input type="checkbox" name="sub" checked></form>"#);
        assert_eq!(f[0].form.build_request(None).body_string(), "sub=on");
    }

    #[test]
    fn multipart_enctype_is_read_from_the_form() {
        let f = forms_of(
            r#"<form method="post" enctype="multipart/form-data"><input type="file" name="cv"></form>"#,
        );
        assert_eq!(f[0].form.enctype, Encoding::Multipart);
    }

    #[test]
    fn five_forms_produce_five_groups_with_no_numeric_labels() {
        // The §30.7 acceptance case.
        let f = forms_of(
            r#"<body>
              <form id="a" action="/login" method="post"><label for="e">Email</label><input id="e" type="email" name="email"><input type="password" name="password"><button>Sign in</button></form>
              <form id="b" action="/search"><label for="q">Search</label><input id="q" name="q"><button>Go</button></form>
              <form id="c" action="/subscribe" method="post"><label for="n">Your email</label><input id="n" type="email" name="e"><button>Subscribe</button></form>
              <form id="d" action="/comment" method="post"><label for="cm">Comment</label><textarea id="cm" name="body"></textarea><button>Post</button></form>
              <form id="e2" action="/filter"><label for="pr">Max price</label><input id="pr" type="number" name="max"><button>Apply</button></form>
            </body>"#,
        );
        assert_eq!(f.len(), 5);
        for ef in &f {
            for field in ef.form.visible_fields() {
                assert!(!field.label.value.is_empty());
                assert!(
                    !field.label.value.chars().all(|c| c.is_ascii_digit()),
                    "numeric label: {:?}",
                    field.label.value
                );
                assert!(
                    !field.label.value.to_lowercase().starts_with("input "),
                    "generic label: {:?}",
                    field.label.value
                );
            }
        }
    }

    #[test]
    fn two_forms_in_the_same_landmark_are_still_told_apart() {
        let f = forms_of(
            r#"<body><header>
                 <form action="/a"><input name="q" aria-label="Search"></form>
                 <form action="/b"><input name="q" aria-label="Search"></form>
               </header></body>"#,
        );
        let labels: Vec<String> = f.iter().map(|x| x.form.display_label()).collect();
        assert_eq!(labels.len(), 2);
        assert_ne!(
            labels[0], labels[1],
            "identical groups must be distinguishable: {labels:?}"
        );
    }

    #[test]
    fn duplicate_labels_get_origin_hints() {
        let f = forms_of(
            r#"<body>
                 <header><form action="/s"><input name="q" aria-label="Search"></form></header>
                 <footer><form action="/s"><input name="q" aria-label="Search"></form></footer>
               </body>"#,
        );
        let hints: Vec<Option<String>> = f
            .iter()
            .flat_map(|x| x.form.visible_fields())
            .map(|x| x.origin_hint.clone())
            .collect();
        assert!(hints.iter().any(|h| h.as_deref() == Some("header")));
        assert!(hints.iter().any(|h| h.as_deref() == Some("footer")));
        // And the display labels differ, which is the point.
        let labels: Vec<String> = f
            .iter()
            .flat_map(|x| x.form.visible_fields())
            .map(Field::display_label)
            .collect();
        assert_ne!(labels[0], labels[1]);
    }

    #[test]
    fn disabled_and_readonly_are_recorded_separately() {
        let f = forms_of(
            r#"<form method="post"><input name="a" disabled value="1"><input name="b" readonly value="2"></form>"#,
        );
        let form = &f[0].form;
        assert!(form.fields[0].disabled);
        assert!(form.fields[1].readonly);
        assert_eq!(form.build_request(None).body_string(), "b=2");
    }

    #[test]
    fn form_limit_is_respected() {
        let html = format!(
            "<body>{}</body>",
            "<form><input name='x'></form>".repeat(50)
        );
        let d = parse(&html, 500_000, 512);
        let mut ids = IdGen::new();
        let f = extract_forms(&d, None, &mut ids, 5);
        assert!(f.len() <= 6, "cap plus at most one synthetic form");
    }

    #[test]
    fn no_forms_yields_no_groups() {
        assert!(forms_of("<body><p>Just prose.</p></body>").is_empty());
    }

    #[test]
    fn nested_form_markup_does_not_loop() {
        // Browsers reject nested forms; the parser un-nests them. Just assert we finish.
        let f = forms_of("<form><form><input name='a'></form></form>");
        assert!(!f.is_empty());
    }
}
