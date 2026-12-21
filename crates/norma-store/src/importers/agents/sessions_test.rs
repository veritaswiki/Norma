use norma_core::json_obj;

use super::extract_json_text;

#[test]
fn extract_json_text_handles_nested_arrays_and_parts() {
    let complex = json_obj!({
        "content": [
            "  ",
            "hello",
            {"type": "tool_use", "name": "bash", "text": "run"},
            {"output_text": "done"}
        ]
    });
    assert_eq!(
        extract_json_text(&complex),
        "hello\nrun\n[tool_use:bash]\ndone"
    );

    let parts_only = json_obj!({
        "parts": [
            {"text": "p1"},
            {"content": "   "},
            {"parts": ["p2"]}
        ]
    });
    assert_eq!(extract_json_text(&parts_only), "p1\np2");
}
