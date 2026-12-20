use crate::{SourceMap, Span};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Label {
    pub span: Span,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Suggestion {
    pub span: Span,
    pub replacement: String,
    pub message: String,
}

/// A source diagnostic with an optional primary label and machine-applicable fix.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub span: Span,
    pub labels: Vec<Label>,
    pub suggestion: Option<Suggestion>,
}

impl Diagnostic {
    pub fn error(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            severity: Severity::Error,
            code: code.into(),
            message: message.into(),
            span,
            labels: Vec::new(),
            suggestion: None,
        }
    }

    pub fn warning(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            severity: Severity::Warning,
            code: code.into(),
            message: message.into(),
            span,
            labels: Vec::new(),
            suggestion: None,
        }
    }

    pub fn with_label(mut self, span: Span, message: impl Into<String>) -> Self {
        self.labels.push(Label {
            span,
            message: message.into(),
        });
        self
    }

    pub fn with_suggestion(
        mut self,
        span: Span,
        replacement: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        self.suggestion = Some(Suggestion {
            span,
            replacement: replacement.into(),
            message: message.into(),
        });
        self
    }

    /// Render one JSONL record. Locations use one-based Unicode scalar columns.
    pub fn render_json(&self, sources: &SourceMap) -> String {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        };
        let location = json_location(sources, self.span);
        let suggestion = self.suggestion.as_ref().map(|suggestion| {
            serde_json::json!({
                "message": suggestion.message,
                "replacement": suggestion.replacement,
                "location": json_location(sources, suggestion.span),
            })
        });
        serde_json::json!({
            "code": self.code,
            "severity": severity,
            "message": self.message,
            "file": location["file"],
            "line_start": location["line_start"],
            "col_start": location["col_start"],
            "line_end": location["line_end"],
            "col_end": location["col_end"],
            "suggestion": suggestion,
        })
        .to_string()
    }

    /// Renders the primary location and source underline. Unknown files still produce a useful header.
    pub fn render(&self, sources: &SourceMap) -> String {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        };
        let mut output = format!("{severity}[{}]: {}", self.code, self.message);

        let Some(file) = sources.file(self.span.file) else {
            output.push_str(&format!("\n  --> <unknown>:{}", self.span));
            return output;
        };

        let source = file.source();
        let start = clamp_boundary(source, (self.span.start as usize).min(source.len()));
        let end = clamp_boundary(source, (self.span.end as usize).min(source.len())).max(start);
        let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
        let line_end = source[start..]
            .find('\n')
            .map_or(source.len(), |offset| start + offset);
        let line = source[..line_start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        let column = source[line_start..start].chars().count() + 1;
        let line_text = &source[line_start..line_end];
        let underline_start = source[line_start..start].chars().count();
        let underline_end = source[line_start..end.min(line_end)].chars().count();
        let underline_len = underline_end.saturating_sub(underline_start).max(1);

        output.push_str(&format!("\n  --> {}:{line}:{column}", file.name()));
        output.push_str(&format!("\n{line:>4} | {line_text}"));
        output.push_str(&format!(
            "\n     | {}{}",
            " ".repeat(underline_start),
            "^".repeat(underline_len)
        ));
        for label in &self.labels {
            output.push_str(&format!("\n     = {}", label.message));
        }
        if let Some(suggestion) = &self.suggestion {
            output.push_str(&format!(
                "\n     = help: {} (replace with `{}`)",
                suggestion.message, suggestion.replacement
            ));
        }
        output
    }
}

fn json_location(sources: &SourceMap, span: Span) -> serde_json::Value {
    let Some(file) = sources.file(span.file) else {
        return serde_json::json!({
            "file": null, "line_start": null, "col_start": null,
            "line_end": null, "col_end": null,
        });
    };
    let source = file.source();
    let start = clamp_boundary(source, (span.start as usize).min(source.len()));
    let end = clamp_boundary(source, (span.end as usize).min(source.len())).max(start);
    let position = |offset: usize| {
        let prefix = &source[..offset];
        let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
        let column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        (line, column)
    };
    let (line_start, col_start) = position(start);
    let (line_end, col_end) = position(end);
    serde_json::json!({
        "file": file.name(), "line_start": line_start, "col_start": col_start,
        "line_end": line_end, "col_end": col_end,
    })
}

fn clamp_boundary(source: &str, mut offset: usize) -> usize {
    while !source.is_char_boundary(offset) {
        offset = offset.saturating_sub(1);
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileId, SourceMap};

    #[test]
    fn renders_code_location_and_exact_caret_width() {
        let mut sources = SourceMap::new();
        let file = sources.add_file("main.stl", "fn main() { @ }\n");
        let diagnostic =
            Diagnostic::error("E0001", "unexpected character", Span::new(file, 12, 13));
        let rendered = diagnostic.render(&sources);
        assert!(rendered.contains("error[E0001]: unexpected character"));
        assert!(rendered.contains("--> main.stl:1:13"));
        assert!(rendered.contains("|             ^"));
    }

    #[test]
    fn unknown_file_does_not_panic() {
        let diagnostic = Diagnostic::error("E", "problem", Span::new(FileId(7), 0, 1));
        assert!(diagnostic.render(&SourceMap::new()).contains("<unknown>"));
    }

    #[test]
    fn json_diagnostic_uses_unicode_columns_and_includes_suggestion() {
        let mut sources = SourceMap::new();
        let file = sources.add_file("unicode.stl", "fn café() { @ }\n");
        let diagnostic = Diagnostic::error("E0001", "unexpected token", Span::new(file, 14, 15))
            .with_suggestion(Span::new(file, 14, 15), "0", "replace with a value");
        let json: serde_json::Value =
            serde_json::from_str(&diagnostic.render_json(&sources)).unwrap();
        assert_eq!(json["code"], "E0001");
        assert_eq!(json["severity"], "error");
        assert_eq!(json["file"], "unicode.stl");
        assert_eq!(json["line_start"], 1);
        assert_eq!(json["col_start"], 14);
        assert_eq!(json["suggestion"]["replacement"], "0");
    }

    #[test]
    fn json_diagnostic_with_unknown_file_has_null_location() {
        let diagnostic = Diagnostic::error("E", "problem", Span::new(FileId(7), 0, 1));
        let json: serde_json::Value =
            serde_json::from_str(&diagnostic.render_json(&SourceMap::new())).unwrap();
        assert!(json["file"].is_null());
        assert!(json["line_start"].is_null());
    }
}
