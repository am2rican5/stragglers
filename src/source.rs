//! Tells test code from library code, from the sources of the package under test.

use std::borrow::Cow;
use std::path::Path;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

/// The parts of paths that `STRAGGLERS_IGNORE` lists.
pub(crate) fn ignored_paths() -> Vec<String> {
    let paths = std::env::var("STRAGGLERS_IGNORE").unwrap_or_default();
    paths
        .split(',')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Lists are written with slashes on every platform.
pub(crate) fn is_listed(paths: &[String], file: &str) -> bool {
    let file = if file.contains('\\') {
        Cow::from(file.replace('\\', "/"))
    } else {
        file.into()
    };
    paths.iter().any(|path| file.contains(path.as_str()))
}

/// Whether a line is in a test file or in a `#[cfg(test)]` item of the package under test.
pub(crate) fn is_test_code(file: &str, line: u32) -> bool {
    let file = Path::new(file);
    // Dependencies have absolute paths, and are never built with `cfg(test)`.
    if file.is_absolute() {
        return false;
    }
    let is_test_name = |name: &str| {
        matches!(name, "test" | "tests") || name.ends_with("_test") || name.ends_with("_tests")
    };
    let mut names = file.with_extension("");
    while let Some(name) = names.file_name() {
        if name.to_str().is_some_and(is_test_name) {
            return true;
        }
        names.pop();
    }
    read_tokens(file).is_some_and(|tokens| is_in_test_item(tokens, line as usize))
        || is_test_module(file)
}

/// Whether the parent of a module file declares it, or is itself declared, as `#[cfg(test)] mod name;`.
fn is_test_module(file: &Path) -> bool {
    let (Some(mut dir), Some(mut name)) = (file.parent(), file.file_stem()) else {
        return false;
    };
    if name == "lib" || name == "main" {
        return false;
    }
    if name == "mod" {
        let (Some(parent), Some(module)) = (dir.parent(), dir.file_name()) else {
            return false;
        };
        (dir, name) = (parent, module);
    }
    let Some(name) = name.to_str() else {
        return false;
    };
    let parents = [
        dir.join("lib.rs"),
        dir.join("main.rs"),
        dir.join("mod.rs"),
        dir.with_extension("rs"),
    ];
    parents.iter().any(|parent| {
        let declared = read_tokens(parent).and_then(|tokens| declares_module(tokens, name));
        declared.is_some_and(|for_tests| for_tests || is_test_module(parent))
    })
}

/// Whether `mod name;` is for tests only, or `None` if there is no such module.
fn declares_module(tokens: TokenStream, name: &str) -> Option<bool> {
    let mut is_test = false;
    let mut last = [None, None];
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match &token {
            TokenTree::Punct(punct) if punct.as_char() == '#' => {
                if let Some(TokenTree::Group(attribute)) = tokens.peek() {
                    is_test |= is_cfg_test(attribute.stream());
                    tokens.next();
                }
            }
            TokenTree::Punct(punct) if punct.as_char() == ';' => {
                if last == [Some("mod".to_owned()), Some(name.to_owned())] {
                    return Some(is_test);
                }
                is_test = false;
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => is_test = false,
            _ => {}
        }
        last = [last[1].take(), Some(token.to_string())];
    }
    None
}

fn read_tokens(file: &Path) -> Option<TokenStream> {
    read_source(file)?.parse().ok()
}

/// Paths are relative to the workspace, which is the package itself or a folder above it.
pub(crate) fn read_source(file: &Path) -> Option<String> {
    let package = std::env::var_os("CARGO_MANIFEST_DIR")?;
    let read = |dir: &Path| std::fs::read_to_string(dir.join(file)).ok();
    Path::new(&package).ancestors().find_map(read)
}

fn is_in_test_item(tokens: TokenStream, line: usize) -> bool {
    let mut is_test = false;
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == '#' => {
                if let Some(TokenTree::Group(attribute)) = tokens.peek() {
                    is_test |= is_cfg_test(attribute.stream());
                    tokens.next();
                }
            }
            // The item with the attribute ends here.
            TokenTree::Punct(punct) if matches!(punct.as_char(), ';' | ',') => is_test = false,
            TokenTree::Group(group) => {
                let lines = group.span_open().start().line..=group.span_close().end().line;
                if lines.contains(&line) {
                    return is_test || is_in_test_item(group.stream(), line);
                }
                is_test &= group.delimiter() != Delimiter::Brace;
            }
            _ => {}
        }
    }
    false
}

fn is_cfg_test(attribute: TokenStream) -> bool {
    fn needs_test(condition: TokenStream) -> bool {
        let mut tokens = condition.into_iter();
        while let Some(token) = tokens.next() {
            match token {
                TokenTree::Ident(name) if name == "test" => return true,
                TokenTree::Ident(name) if name == "not" => drop(tokens.next()),
                TokenTree::Group(group) if needs_test(group.stream()) => return true,
                _ => {}
            }
        }
        false
    }
    let mut tokens = attribute.into_iter();
    matches!(tokens.next(), Some(TokenTree::Ident(name)) if name == "cfg")
        && needs_test(tokens.collect())
}

#[cfg(test)]
mod tests {
    use super::{declares_module, is_in_test_item, is_listed, is_test_code};

    #[test]
    fn matches_listed_paths_on_every_platform() {
        let paths = ["fixture/".to_owned(), "tokio-1".to_owned()];
        assert!(
            is_listed(&paths, "fixture/src/lib.rs") && is_listed(&paths, r"fixture\src\lib.rs")
        );
        assert!(
            is_listed(&paths, r"C:\registry\tokio-1.54.2\src\task.rs")
                && !is_listed(&paths, r"src\lib.rs")
        );
        assert!(!is_listed(&[], "src/lib.rs"));
    }

    const SOURCE: &str = r#"fn library() {}
#[cfg(not(test))]
mod real {
    fn library() {}
}
#[cfg(feature = "test")]
mod optional {
    fn library() {}
}
#[cfg(test)]
use std::fmt;
mod plain {
    fn library() {}
    #[cfg(all(test, feature = "net"))]
    #[allow(unused)]
    // Comment
    pub(crate) mod inner_tests {
        mod nested {
        }
        fn test() {}
    }
    fn library() {}
}
#[cfg(test)]
mod other;
fn library() {}
#[cfg(test)]
mod tests {
    const JSON: &str = "{
}";
    fn test() {}
}
#[cfg(test)]
impl Server {
    fn test() {}
}
fn library() {}
"#;

    #[test]
    fn tells_test_items_from_library_code() {
        let mut seen = [0, 0];
        for (index, text) in SOURCE.lines().enumerate() {
            let is_test = is_in_test_item(SOURCE.parse().unwrap(), index + 1);
            match text.trim() {
                "fn library() {}" => assert!(!is_test, "line {}", index + 1),
                "fn test() {}" => assert!(is_test, "line {}", index + 1),
                _ => continue,
            }
            seen[usize::from(is_test)] += 1;
        }
        assert_eq!(seen, [7, 3]);
    }

    #[test]
    fn finds_its_own_source() {
        assert!(is_test_code(file!(), line!()));
    }

    #[test]
    fn reads_module_declarations() {
        let source = r#"#[cfg(any(test, feature = "testing"))]
            #[doc(hidden)]
            pub mod fake_server;
            mod server;
            #[cfg(test)]
            mod inline { mod inner; }
            pub(crate) mod client;"#;
        let declared = |name| declares_module(source.parse().unwrap(), name);
        assert_eq!(declared("fake_server"), Some(true));
        assert_eq!([declared("server"), declared("client")], [Some(false); 2]);
        assert_eq!([declared("inner"), declared("missing")], [None; 2]);
    }

    #[test]
    fn follows_modules_to_the_file_that_declares_them() {
        assert!(is_test_code("src/helper/deep.rs", 1));
        assert!(is_test_code("src/helper.rs", 1));
        assert!(!is_test_code("src/threads.rs", 1));
    }
}
