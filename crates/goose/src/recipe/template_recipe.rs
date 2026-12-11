use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use crate::recipe::{Recipe, BUILT_IN_RECIPE_DIR_PARAM};
use anyhow::Result;
use minijinja::{Environment, UndefinedBehavior};
use regex::Regex;

const CURRENT_TEMPLATE_NAME: &str = "recipe";
const OPEN_BRACE: &str = "{{";
const CLOSE_BRACE: &str = "}}";

/// Make recipe text safe to hand to minijinja: anything that is not a
/// construct the recipe could legitimately use is wrapped in `{% raw %}`.
///
/// Recipes are minijinja templates, and callers (the eval runner, any user
/// whose task text is spliced into a recipe) put free-form prose in them.
/// Benchmark b18/b19 (django__django-12262) failed before the first model call
/// with `unknown statement hello (in recipe:317)` because the issue text
/// contained the Django tag `{% hello greeting='hi' %}`. So three kinds of
/// foreign syntax are neutralised: `{{ … }}` expressions minijinja cannot
/// parse, `{% … %}` statements minijinja does not know, and every `{# … #}`
/// comment. Existing `{% raw %}` regions are never touched (wrapping inside one
/// would nest raw blocks and break on the inner `{% endraw %}`).
fn preprocess_template_variables(content: &str) -> Result<String> {
    let content = map_outside_raw(content, |segment| {
        let all_template_variables = extract_template_variables(segment);
        let complex_template_variables = filter_complex_variables(&all_template_variables);
        let unparsable_template_variables =
            filter_unparseable_variables(&complex_template_variables)?;
        replace_unparseable_vars_with_raw(segment, &unparsable_template_variables)
    })?;
    map_outside_raw(&content, |segment| Ok(wrap_foreign_tags_in_raw(segment)))
}

/// Apply `f` to every stretch of `content` outside a `{% raw %}` …
/// `{% endraw %}` region, copying the raw tags and raw bodies verbatim. A stray
/// `{% endraw %}` while not inside a raw region is plain outside text (not a
/// boundary): it may sit inside a foreign tag the caller still has to see whole
/// (`{% hello a='{% endraw %}' %}`), and the splitting trick in [`wrap_in_raw`]
/// leaves one inside a string literal on a second preprocessing pass.
fn map_outside_raw(content: &str, f: impl Fn(&str) -> Result<String>) -> Result<String> {
    let raw_tag_re = Regex::new(r"\{%[-+]?\s*(raw|endraw)\s*[-+]?%\}").unwrap();
    let mut out = String::with_capacity(content.len());
    let mut pos = 0;
    let mut in_raw = false;
    for caps in raw_tag_re.captures_iter(content) {
        let tag = caps.get(0).unwrap();
        let is_open = &caps[1] == "raw";
        if in_raw {
            if is_open {
                // A literal `{% raw %}` inside raw text: still raw.
                continue;
            }
            out.push_str(content.get(pos..tag.end()).unwrap_or(""));
            in_raw = false;
            pos = tag.end();
        } else if is_open {
            out.push_str(&f(content.get(pos..tag.start()).unwrap_or(""))?);
            out.push_str(tag.as_str());
            in_raw = true;
            pos = tag.end();
        }
    }
    let tail = content.get(pos..).unwrap_or("");
    if in_raw {
        out.push_str(tail);
    } else {
        out.push_str(&f(tail)?);
    }
    Ok(out)
}

/// Wrap `text` in `{% raw %}…{% endraw %}` so minijinja emits it verbatim.
/// A literal `{% endraw %}` inside `text` would close the region early, so only
/// its opening `{%` is broken out: `{% endraw %}{{ "{%" }}{% raw %}` followed by
/// the rest of the tag (` endraw %}`). The splice holds nothing but delimiters
/// and a two-character quoted string, so it needs no escaping, and the leftover
/// fragment sits inside a raw region where it is inert.
fn wrap_in_raw(text: &str) -> String {
    let endraw_re = Regex::new(r"\{%[-+]?\s*endraw\s*[-+]?%\}").unwrap();
    let body = endraw_re.replace_all(text, |caps: &regex::Captures| {
        format!(
            "{{% endraw %}}{{{{ \"{{%\" }}}}{{% raw %}}{}",
            caps[0].get(2..).unwrap_or("")
        )
    });
    format!("{{% raw %}}{body}{{% endraw %}}")
}

/// minijinja's statement keywords, open and close forms. A `{% … %}` tag whose
/// first word is one of these is a construct a recipe may legitimately use and
/// is left alone; anything else is foreign syntax (Django/Liquid/Handlebars
/// tags in task text) and gets wrapped in raw. This mirrors minijinja 2.x's
/// parser and must be extended if the crate is upgraded and gains statements.
/// (A parse probe of the single tag was tried and rejected: a lone `{% endif %}`
/// or `{% endblock %}` fails to parse too, so it cannot tell known from unknown.)
const MINIJINJA_STATEMENTS: &[&str] = &[
    "if",
    "elif",
    "else",
    "endif",
    "for",
    "endfor",
    "block",
    "endblock",
    "extends",
    "include",
    "import",
    "from",
    "macro",
    "endmacro",
    "call",
    "endcall",
    "set",
    "endset",
    "filter",
    "endfilter",
    "with",
    "endwith",
    "autoescape",
    "endautoescape",
    "raw",
    "endraw",
    "do",
    "break",
    "continue",
];

/// Wrap every `{# … #}` comment and every `{% … %}` tag whose statement is not
/// in [`MINIJINJA_STATEMENTS`] in raw, so legitimate `{% if %}…{% endif %}` is
/// left alone.
fn wrap_foreign_tags_in_raw(segment: &str) -> String {
    let tag_re = Regex::new(r"(?s)\{%.*?%\}|\{#.*?#\}").unwrap();
    tag_re
        .replace_all(segment, |caps: &regex::Captures| {
            let tag = &caps[0];
            if tag.starts_with("{#") || !is_known_statement_tag(tag) {
                wrap_in_raw(tag)
            } else {
                tag.to_string()
            }
        })
        .into_owned()
}

fn is_known_statement_tag(tag: &str) -> bool {
    let inner = tag
        .get(2..)
        .unwrap_or("")
        .trim_start_matches(['-', '+'])
        .trim_start();
    let word: String = inner
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    MINIJINJA_STATEMENTS.contains(&word.as_str())
}

fn extract_template_variables(content: &str) -> Vec<String> {
    let template_var_re = Regex::new(r"\{\{(.*?)\}\}").unwrap();
    template_var_re
        .captures_iter(content)
        .map(|cap| cap[1].to_string())
        .collect()
}

// filter out variables that are not only alphanumeric and underscores
fn filter_complex_variables(template_variables: &[String]) -> Vec<String> {
    let valid_var_re = Regex::new(r"^\s*[a-zA-Z_][a-zA-Z0-9_]*\s*$").unwrap();
    template_variables
        .iter()
        .filter(|var| !valid_var_re.is_match(var))
        .cloned()
        .collect()
}

fn filter_unparseable_variables(template_variables: &[String]) -> Result<Vec<String>> {
    let mut vars_to_convert = Vec::new();

    for var in template_variables {
        let trimmed = var.trim();

        if trimmed.starts_with('\'') || trimmed.starts_with('"') {
            continue;
        }

        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::Lenient);

        let test_template = format!(
            "{open}{content}{close}",
            open = OPEN_BRACE,
            content = var,
            close = CLOSE_BRACE
        );
        if env.template_from_str(&test_template).is_err() {
            vars_to_convert.push(var.clone());
        }
    }

    Ok(vars_to_convert)
}

fn replace_unparseable_vars_with_raw(
    content: &str,
    unparsable_template_variables: &[String],
) -> Result<String> {
    let mut result = content.to_string();

    for var in unparsable_template_variables {
        let pattern = format!(
            "{open}{content}{close}",
            open = OPEN_BRACE,
            content = var,
            close = CLOSE_BRACE
        );
        let replacement = format!(
            "{{% raw %}}{open}{content}{close}{{% endraw %}}",
            open = OPEN_BRACE,
            close = CLOSE_BRACE,
            content = var
        );
        result = result.replace(&pattern, &replacement);
    }

    Ok(result)
}

pub fn render_recipe_content_with_params(
    content: &str,
    params: &HashMap<String, String>,
) -> Result<String> {
    // Pre-process content to replace empty double quotes with single quotes
    // This prevents MiniJinja from escaping "" to "\"\"" which would break YAML parsing
    let re = Regex::new(r#":\s*"""#).unwrap();
    let content_with_empty_quotes_replaced = re.replace_all(content, ": ''");

    // Pre-process template variables to convert invalid variable names to raw content
    let content_with_safe_variables =
        preprocess_template_variables(&content_with_empty_quotes_replaced)?;

    let env = add_template_in_env(
        &content_with_safe_variables,
        params.get(BUILT_IN_RECIPE_DIR_PARAM).cloned(),
        UndefinedBehavior::Strict,
    )?;
    let template = env.get_template(CURRENT_TEMPLATE_NAME).unwrap();
    let rendered_content = template
        .render(params)
        .map_err(|e| anyhow::anyhow!("Failed to render the recipe {}", e))?;
    Ok(rendered_content)
}

fn add_template_in_env(
    content: &str,
    recipe_dir: Option<String>,
    undefined_behavior: UndefinedBehavior,
) -> Result<Environment<'_>> {
    let mut env = minijinja::Environment::new();
    env.set_undefined_behavior(undefined_behavior);

    if let Some(recipe_dir) = recipe_dir {
        env.set_loader(move |name| {
            let path = Path::new(recipe_dir.as_str()).join(name);
            match std::fs::read_to_string(&path) {
                Ok(content) => Ok(Some(content)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(minijinja::Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    "could not read template",
                )
                .with_source(e)),
            }
        });
    }

    env.add_template(CURRENT_TEMPLATE_NAME, content)?;
    Ok(env)
}

fn get_env_with_template_variables(
    content: &str,
    recipe_dir: Option<String>,
    undefined_behavior: UndefinedBehavior,
) -> Result<(Environment<'_>, HashSet<String>)> {
    let env = add_template_in_env(content, recipe_dir, undefined_behavior)?;
    let template_variables = {
        let template = env.get_template(CURRENT_TEMPLATE_NAME).unwrap();
        let captured = template.render_captured(())?;
        let state = captured.state();
        let mut vars = HashSet::new();
        for (_, tmpl) in state.env().templates() {
            vars.extend(tmpl.undeclared_variables(true));
        }
        vars
    };
    Ok((env, template_variables))
}

fn uses_template_inheritance(content: &str) -> bool {
    let re = Regex::new(r"\{%-?\s*(extends|include)").unwrap();
    re.is_match(content)
}

pub fn parse_recipe_content(
    content: &str,
    recipe_dir: Option<String>,
) -> Result<(Recipe, HashSet<String>)> {
    // Pre-process template variables to handle invalid variable names
    let preprocessed_content = preprocess_template_variables(content)?;

    let (env, template_variables) = get_env_with_template_variables(
        &preprocessed_content,
        recipe_dir,
        UndefinedBehavior::Lenient,
    )?;
    let template = env.get_template(CURRENT_TEMPLATE_NAME).unwrap();

    // Detect if template uses inheritance or includes
    let recipe_content = if uses_template_inheritance(&preprocessed_content) {
        // Must render to resolve inheritance
        template
            .render(())
            .map_err(|e| anyhow::anyhow!("Failed to parse the recipe {}", e))?
    } else {
        // Preserve conditionals and variables as-is
        preprocessed_content
    };

    let recipe = Recipe::from_content(&recipe_content)?;
    // return recipe (without loading any variables) and the variable names that are in the recipe
    Ok((recipe, template_variables))
}

#[cfg(test)]
mod tests {
    mod render_content_with_params_tests {
        use std::collections::HashMap;

        use crate::recipe::template_recipe::render_recipe_content_with_params;

        #[test]
        fn test_render_content_with_params() {
            // Test basic parameter substitution
            let content = "Hello {{ name }}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("name".to_string(), "World".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello World!");

            // Test empty parameter substitution
            let content = "Hello {{ empty }}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("empty".to_string(), "".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello !");

            // Test multiple parameters
            let content = "{{ greeting }} {{ name }}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("greeting".to_string(), "Hi".to_string()),
                ("name".to_string(), "Alice".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hi Alice!");

            // Test missing parameter results in error
            let content = "Hello {{ missing }}!";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let err = render_recipe_content_with_params(content, &params).unwrap_err();
            let error_msg = err.to_string();
            assert!(error_msg.contains("Failed to render the recipe"));

            // Test invalid template syntax results in error
            let content = "Hello {{ unclosed";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let err = render_recipe_content_with_params(content, &params).unwrap_err();
            assert!(err.to_string().contains("unexpected end of input"));
        }

        #[test]
        fn test_render_content_with_spaced_variables() {
            let content = "Hello {{hf model org}}_{{hf model name}}!";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello {{hf model org}}_{{hf model name}}!");

            let content = "Hello {{hf model org}_{hf model name}}!";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello {{hf model org}_{hf model name}}!");

            let content = "Hello {{valid_var}}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("valid_var".to_string(), "World".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello World!");

            let content = "{{valid_var}} and {{invalid var}}";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("valid_var".to_string(), "Hello".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello and {{invalid var}}");
        }

        #[test]
        fn test_empty_prompt() {
            let content = r#"
prompt: ""
name: "Simple Recipe"
description: "A test recipe"
"#;
            let params = HashMap::from([("recipe_dir".to_string(), "test_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();

            assert!(result.contains("prompt: ''"));
            assert!(!result.contains(r#"prompt: "\"\"""#)); // Should not contain escaped quotes

            assert!(result.contains(r#"name: "Simple Recipe""#));
        }

        #[test]
        fn test_jinja_escape_syntax() {
            let content = r#"{{'{{param_key}}'}}"#;
            let params = HashMap::from([("recipe_dir".to_string(), "test_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "{{param_key}}");
        }
    }

    mod foreign_syntax_tests {
        use super::super::*;

        fn render(content: &str, params: &[(&str, &str)]) -> String {
            let params: HashMap<String, String> = params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            render_recipe_content_with_params(content, &params).unwrap()
        }

        #[test]
        fn unknown_statement_renders_verbatim() {
            // minijinja drops a single trailing newline (keep_trailing_newline
            // is off), as it does for every existing recipe.
            let content = "prompt: |-\n  use {% hello greeting='hi' %} here\n";
            assert_eq!(render(content, &[]), content.trim_end_matches('\n'));
        }

        #[test]
        fn comment_renders_verbatim() {
            let content = "prompt: |-\n  a {# c #} b\n";
            assert_eq!(render(content, &[]), content.trim_end_matches('\n'));
        }

        #[test]
        fn literal_endraw_in_wrapped_text_renders_verbatim() {
            let content = "x {% hello a='{% endraw %}' %} y";
            assert_eq!(render(content, &[]), content);
        }

        #[test]
        fn whole_raw_wrapped_prompt_with_endraw_renders_verbatim() {
            let prompt = "{% hello %} {{ not a var }} {# c #} {% endraw %} tail";
            let content = format!("prompt: |-\n  {}\n", wrap_in_raw(prompt));
            assert_eq!(render(&content, &[]), format!("prompt: |-\n  {prompt}"));
        }

        #[test]
        fn legitimate_if_block_still_works() {
            let content = "{% if x == 'a' %}yes{% else %}no{% endif %}";
            assert_eq!(render(content, &[("x", "a")]), "yes");
            assert_eq!(render(content, &[("x", "b")]), "no");
        }

        #[test]
        fn valid_param_still_substitutes_next_to_foreign_tags() {
            let content = "{{ valid_param }} {% hello %} {# c #}";
            assert_eq!(
                render(content, &[("valid_param", "V")]),
                "V {% hello %} {# c #}"
            );
        }

        #[test]
        fn preprocessing_is_idempotent() {
            let content = "{% hello a='{% endraw %}' %} {{ not a var }} {# c #}";
            let once = preprocess_template_variables(content).unwrap();
            let twice = preprocess_template_variables(&once).unwrap();
            assert_eq!(once, twice);
        }

        #[test]
        fn eval_runner_prompt_renders_byte_for_byte() {
            // `permagent-eval` cannot depend on this crate (cycle), so the
            // runner-to-renderer round trip is asserted here.
            let prompt = "a {% hello greeting='hi' %} b {{ not a var }} c {# c #} d {% endraw %} e\n  indented";
            let base = "version: \"1.0.0\"\ntitle: T\ninstructions: |\n  hi\n";
            let yaml = permagent_eval::recipe_with_prompt(base, prompt);
            let rendered = render(&yaml, &[]);
            let value: serde_yaml::Value = serde_yaml::from_str(&rendered).unwrap();
            assert_eq!(value["prompt"].as_str(), Some(prompt), "{rendered}");
            assert_eq!(value["title"].as_str(), Some("T"));
        }
    }
}
