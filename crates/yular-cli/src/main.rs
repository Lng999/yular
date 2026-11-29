//! The `yular` command-line entry point.

fn main() {
    println!("{}", banner());
}

/// The one-line banner printed when `yular` starts.
fn banner() -> String {
    format!("yular {}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::banner;

    #[test]
    fn banner_names_the_tool_and_its_version() {
        assert_eq!(banner(), format!("yular {}", env!("CARGO_PKG_VERSION")));
    }
}
