//! The attribute macro of [stragglers](https://docs.rs/stragglers). Use it from there.

use proc_macro::{Delimiter, Group, TokenStream, TokenTree};

/// `#[tokio::test]` with the same arguments, run through `stragglers::__private::run`.
#[proc_macro_attribute]
pub fn test(args: TokenStream, item: TokenStream) -> TokenStream {
    expand(&args.to_string(), item).unwrap_or_else(|error| {
        let error = format!("::core::compile_error!({error:?});");
        error.parse().expect("a valid macro call")
    })
}

fn expand(args: &str, item: TokenStream) -> Result<TokenStream, String> {
    let mut options = String::from("::stragglers::__private::Options::default()");
    let (mut multi_thread, mut workers, mut paused) = (false, false, false);
    for arg in args.split(',').map(str::trim).filter(|arg| !arg.is_empty()) {
        match arg
            .split_once('=')
            .map(|(name, value)| (name.trim(), value.trim()))
        {
            Some(("flavor", "\"current_thread\"")) => {}
            Some(("flavor", "\"local\"")) => options.push_str(".local()"),
            Some(("flavor", "\"multi_thread\"")) => {
                multi_thread = true;
                options.push_str(".multi_thread()");
            }
            Some((
                name @ ("check_test_tasks" | "ignore" | "start_paused" | "worker_threads"),
                value,
            )) => {
                workers |= name == "worker_threads";
                paused |= name == "start_paused";
                options.push_str(&format!(".{name}({value})"));
            }
            _ => return Err(format!("stragglers::test does not support `{arg}`")),
        }
    }
    if workers && !multi_thread {
        return Err("`worker_threads` needs `flavor = \"multi_thread\"`".to_owned());
    }
    if paused && multi_thread {
        return Err("`start_paused` does not work with `flavor = \"multi_thread\"`".to_owned());
    }

    let mut tokens: Vec<TokenTree> = item.into_iter().collect();
    let body = match tokens.pop() {
        Some(TokenTree::Group(body)) if body.delimiter() == Delimiter::Brace => body,
        _ => return Err("stragglers::test needs a function".to_owned()),
    };
    let is_async =
        |token: &TokenTree| matches!(token, TokenTree::Ident(name) if name.to_string() == "async");
    let keyword = tokens.iter().position(is_async);
    tokens.remove(keyword.ok_or("stragglers::test needs an async function")?);

    let parse = |code: &str| {
        code.parse::<TokenStream>()
            .map_err(|error| error.to_string())
    };
    let mut arguments = parse(&format!("{options}, async move"))?;
    arguments.extend([TokenTree::Group(body)]);
    let mut call = parse("::stragglers::__private::run")?;
    call.extend([TokenTree::Group(Group::new(
        Delimiter::Parenthesis,
        arguments,
    ))]);

    // `#[test]` goes after the other attributes, so that `#[rstest]` and the like run first.
    let is_hash = |token: &TokenTree| matches!(token, TokenTree::Punct(p) if p.as_char() == '#');
    let attributes = 2 * tokens
        .iter()
        .step_by(2)
        .take_while(|token| is_hash(token))
        .count();
    let signature = tokens.split_off(attributes);
    let mut test = TokenStream::from_iter(tokens);
    test.extend(parse("#[::core::prelude::v1::test]")?);
    test.extend(signature);
    test.extend([TokenTree::Group(Group::new(Delimiter::Brace, call))]);
    Ok(test)
}
