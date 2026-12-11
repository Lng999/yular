//! OAuth building blocks shared by provider-specific sign-in protocols.

pub(crate) mod callback;
pub(crate) mod files;
pub(crate) mod random;

/// Describes why a JSON document could not be decoded, without quoting any
/// of it.
///
/// serde_json's own messages quote the values they reject (`invalid type:
/// string "...", expected u64`), so a token in a field of the wrong type
/// would end up in the error message. This keeps only the kind of problem
/// and its position. `what` names the document, such as "the token
/// response".
pub(crate) fn json_error(what: &str, err: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let problem = match err.classify() {
        Category::Io => "could not be read",
        Category::Syntax => "is not valid JSON",
        Category::Data => "has a field that is missing or has the wrong type",
        Category::Eof => "ends too early",
    };
    format!(
        "{what} {problem} (line {}, column {})",
        err.line(),
        err.column()
    )
}
