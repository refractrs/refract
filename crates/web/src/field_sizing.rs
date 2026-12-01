//! Content heights for plain controls. Rich fields use their natural DOM height.
//! Measure a detached editor's contents in a hidden control rather than collapsing
//! the live field, which would disturb selection, scroll position, and anchoring.

use super::*;
use refract_core::FieldSizing;

pub(super) fn measure(dom: &Dom) -> Result<(), JsValue> {
    let Some(window) = web_sys::window() else {
        return Ok(());
    };
    for entry in dom.entries.values() {
        let Some(input) = &entry.element.input else {
            continue;
        };
        if input.rich_text
            || input.sizing != FieldSizing::Content
            || entry.element.style.height.is_some()
            || entry.element.style.fill_height
        {
            entry
                .node
                .style()
                .remove_property("--refract-field-height")?;
            continue;
        }
        let Some(computed) = window.get_computed_style(&entry.node)? else {
            continue;
        };
        let mirror = dom
            .document
            .create_element("textarea")?
            .dyn_into::<web_sys::HtmlTextAreaElement>()?;
        mirror.set_tab_index(-1);
        mirror.set_attribute("aria-hidden", "true")?;
        let style = mirror.style();
        // Use computed values so inherited typography and browser control borders
        // are represented identically in light and shadow roots.
        for property in [
            "font-family",
            "font-size",
            "font-weight",
            "font-style",
            "font-stretch",
            "font-variant",
            "line-height",
            "letter-spacing",
            "text-indent",
            "text-transform",
            "tab-size",
            "word-spacing",
            "padding-top",
            "padding-right",
            "padding-bottom",
            "padding-left",
            "border-top-width",
            "border-right-width",
            "border-bottom-width",
            "border-left-width",
            "border-style",
        ] {
            style.set_property(property, &computed.get_property_value(property)?)?;
        }
        style.set_property("position", "fixed")?;
        style.set_property("visibility", "hidden")?;
        style.set_property("pointer-events", "none")?;
        style.set_property("left", "0")?;
        style.set_property("top", "0")?;
        style.set_property("box-sizing", "border-box")?;
        style.set_property("height", "0")?;
        style.set_property("min-height", "0")?;
        style.set_property("max-height", "none")?;
        style.set_property("overflow", "hidden")?;
        style.set_property("width", &computed.get_property_value("width")?)?;
        style.set_property(
            "white-space",
            if input.multiline { "pre-wrap" } else { "pre" },
        )?;
        style.set_property("overflow-wrap", "anywhere")?;
        let value = entry
            .node
            .dyn_ref::<web_sys::HtmlTextAreaElement>()
            .map(|node| node.value())
            .or_else(|| {
                entry
                    .node
                    .dyn_ref::<web_sys::HtmlInputElement>()
                    .map(|node| node.value())
            })
            .unwrap_or_default();
        mirror.set_value(if value.is_empty() {
            input
                .placeholder
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(" ")
        } else {
            &value
        });
        // Keep the mirror out of the field's layout and accessibility tree.
        dom.root.append_child(&mirror)?;
        let border = ["border-top-width", "border-bottom-width"]
            .into_iter()
            .map(|property| {
                computed
                    .get_property_value(property)
                    .unwrap_or_default()
                    .trim_end_matches("px")
                    .parse::<f64>()
                    .unwrap_or(0.0)
            })
            .sum::<f64>();
        let height = format!("{}px", mirror.scroll_height() as f64 + border);
        mirror.remove();
        if entry
            .node
            .style()
            .get_property_value("--refract-field-height")?
            != height
        {
            entry
                .node
                .style()
                .set_property("--refract-field-height", &height)?;
        }
    }
    Ok(())
}
