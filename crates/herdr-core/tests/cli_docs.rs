//! Human docs use the shipped help, without starting a core or running examples.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

type Reference = BTreeMap<String, String>;

const READS_ITS_ARGUMENTS: &str = "The program reads its arguments itself.";

fn read_help(words: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_herdr-core"))
        .args(words)
        .env("NO_COLOR", "1")
        .env("COLUMNS", "100")
        .output()
        .unwrap();
    assert!(output.status.success(), "help {words:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout)
        .unwrap()
        .replace("\r\n", "\n")
        .replace("Usage: herdr-core.exe", "Usage: circus")
        .replace("Usage: herdr-core", "Usage: circus")
}

fn reference() -> Reference {
    let mut reference = Reference::new();
    let mut pending = vec![String::new()];
    while let Some(path) = pending.pop() {
        let mut words: Vec<_> = path.split_whitespace().collect();
        // The single --help form only leads to the manual, clap's tree has the commands.
        if path.is_empty() {
            words.push("--json");
        }
        words.push("--help");
        let help = read_help(&words);
        if let Some((_, commands)) = help.split_once("Commands:\n") {
            for line in commands.lines().take_while(|line| line.starts_with("  ")) {
                let child = line.split_whitespace().next().unwrap();
                if child != "help" {
                    pending.push(format!("{path} {child}").trim().to_owned());
                }
            }
        }
        reference.insert(path, help);
    }
    reference.extend(built_in());
    reference
}

/// The commands of the built-in extensions, from the script that runs them.
fn built_in() -> Reference {
    let commands = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent-host/src/extensions/commands");
    let folders = std::fs::read_dir(commands.join("built-in")).unwrap().map(|folder| folder.unwrap());
    let extensions =
        folders.map(|folder| json!({ "name": folder.file_name().to_str(), "main": folder.path().join("core.ts") }));
    let start = json!({ "extensions": extensions.collect::<Vec<_>>() });
    let mut node = Command::new("node")
        .arg(commands.join("runner.mjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("Node.js runs the extensions");
    writeln!(node.stdin.as_mut().unwrap(), "{start}").unwrap();
    let lines = BufReader::new(node.stdout.take().unwrap()).lines();
    let ready = lines
        .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap())
        .inspect(|told| assert!(told["failed"].is_null(), "{told}"))
        .find_map(|mut told| told.get_mut("ready").map(Value::take))
        .expect("the extensions load");
    drop(node.stdin.take());
    node.wait().unwrap();
    let command = |command: &Value| {
        let words: Vec<_> = command["words"].as_array().unwrap().iter().map(|word| word.as_str().unwrap()).collect();
        (words.join(" "), command["help"].as_str().unwrap().to_owned())
    };
    ready["commands"].as_array().unwrap().iter().map(command).collect()
}

fn flag_value(help: &str, name: &str) -> Option<bool> {
    help.lines().filter(|line| line.starts_with("  ")).find_map(|line| {
        let declaration = line.trim().split("  ").next().unwrap();
        declaration
            .split_whitespace()
            .any(|word| word.trim_end_matches(',') == name)
            .then(|| declaration.contains(['<', '[']))
    })
}

fn render(reference: &Reference) -> String {
    let mut doc = String::from(
        "# Commands\n\nGenerated from the built binary's help. Do not edit by hand.\n\
         Run `just docs` to refresh it and `just docs-check` to check it.\n\n\
         [Start here](../README.md) for a short tour.\n",
    );
    for (path, help) in reference {
        let title = format!("circus {path}").trim().to_owned();
        doc.push_str(&format!("\n## {title}\n\n```text\n{help}```\n"));
    }
    doc
}

fn check_span(span: &str, reference: &Reference) -> Result<(), String> {
    // Quoted payloads are opaque; this is a docs check, not a shell parser.
    let unquoted =
        span.split(['\'', '"']).enumerate().map(|(i, s)| if i % 2 == 0 { s } else { "_" }).collect::<Vec<_>>().join("");
    let tokens: Vec<_> = unquoted.split_whitespace().collect();
    let start = tokens.iter().enumerate().position(|(i, w)| {
        *w == "circus" && (tokens[..i].iter().all(|w| w.contains('=')) || i > 0 && tokens[i - 1] == "|")
    });
    if start.is_none() && !tokens.first().is_some_and(|w| w.starts_with("--") && *w != "---") {
        return Ok(());
    }
    let mut path = String::new();
    let mut i = start.map_or(0, |i| i + 1);
    while i < tokens.len() {
        let word = tokens[i];
        if matches!(word, "--" | "#" | "|" | ";" | "&&") {
            break;
        }
        // The words after it name a skill and not a command.
        if word == "--skill" {
            break;
        }
        if word.starts_with("--") {
            let flag = word.split('=').next().unwrap();
            let known = if start.is_some() {
                flag_value(&reference[&path], flag).or_else(|| flag_value(&reference[""], flag))
            } else {
                reference.values().find_map(|help| flag_value(help, flag))
            }
            .or_else(|| (flag == "--licenses").then_some(false));
            let Some(takes_value) = known else {
                return Err(format!("unknown flag {flag} for circus {path}"));
            };
            if takes_value && !word.contains('=') {
                i += 1;
            }
        } else if start.is_some() && !word.starts_with('-') {
            if path.is_empty() || reference.keys().any(|p| p.starts_with(&format!("{path} "))) {
                if word.starts_with(['<', '[']) {
                    break;
                }
                path = format!("{path} {word}").trim().into();
                // An extension can add commands below a word that is no command itself.
                let is_group = reference.keys().any(|p| p.starts_with(&format!("{path} ")));
                if !is_group && !reference.contains_key(&path) {
                    return Err(format!("unknown command circus {path}"));
                }
                // The help of a command such as `circus browser` does not list what its program knows.
                if reference.get(&path).is_some_and(|help| help.contains(READS_ITS_ARGUMENTS)) {
                    break;
                }
            } else if matches!(path.as_str(), "run" | "exec") {
                break;
            }
        }
        i += 1;
    }
    Ok(())
}

fn check_markdown(path: &str, text: &str, reference: &Reference) -> Vec<String> {
    let mut errors = Vec::new();
    // A manual for extensions uses the commands of its examples.
    let example = |span: &str| {
        let mut added = text.split("addCommand(\"").skip(1).filter_map(|usage| usage.split(' ').next());
        // The app adds these, and no build of the core has them.
        ["circus work", "circus settings"].iter().any(|added| span.starts_with(added))
            || added.any(|word| span.starts_with(&format!("circus {word} ")))
    };
    for (line, source) in text.lines().enumerate() {
        for span in source.split('`').filter(|span| !example(span)) {
            if let Err(error) = check_span(span, reference) {
                errors.push(format!("{path}:{}: {error}", line + 1));
            }
        }
    }
    errors
}

#[test]
fn help_reference_and_examples_are_current() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reference = reference();
    let rendered = render(&reference);
    let generated = root.join("docs/circus-commands.md");
    if std::env::var_os("HC_UPDATE_DOCS").is_some() {
        std::fs::create_dir_all(generated.parent().unwrap()).unwrap();
        std::fs::write(&generated, &rendered).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(generated).unwrap_or_default().replace("\r\n", "\n"),
        rendered,
        "docs/circus-commands.md is stale; run just docs"
    );
    let mut paths = vec![root.join("README.md")];
    paths.extend(
        markdown_in(&root.join("docs"))
            .into_iter()
            // The reference of Herdr Core, which the fork keeps unchanged, and the generated one of the fork.
            .filter(|p| !p.to_str().unwrap().ends_with("commands.md")), // fork-rename: keep
    );
    paths.sort();
    let errors: Vec<_> = paths
        .into_iter()
        .flat_map(|path| {
            check_markdown(
                path.strip_prefix(&root).unwrap().to_str().unwrap(),
                &std::fs::read_to_string(&path).unwrap(),
                &reference,
            )
        })
        .collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

fn markdown_in(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
    entries.filter(|path| path.extension().is_some_and(|ending| ending == "md")).collect()
}

/// All that `circus --skill` prints for the built-in extensions and for `circus` itself, by the words after `--skill`.
fn skills() -> BTreeMap<String, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: &Path| std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    let mut skills = BTreeMap::from([
        (String::new(), read(&root.join("docs/manual.md"))),
        ("extensions".to_owned(), read(&root.join("skills/circus-extensions/SKILL.md"))),
        ("extensions interface".to_owned(), read(&root.join("docs/extensions.md"))),
    ]);
    let stem = |path: &Path| path.file_stem().unwrap().to_str().unwrap().to_owned();
    for path in markdown_in(&root.join("docs/skills")) {
        skills.insert(stem(&path), read(&path));
    }
    for folder in std::fs::read_dir(root.join("crates/agent-host/src/extensions/commands/built-in")).unwrap() {
        let folder = folder.unwrap().path();
        for path in markdown_in(&folder.join("skill")) {
            let words = format!("{} {}", stem(&folder), stem(&path));
            let words = words.strip_suffix(" SKILL").unwrap_or(&words).to_owned();
            skills.insert(words, read(&path));
        }
    }
    skills
}

/// The commands without commands of their own that no skill names.
fn unnamed<'a>(text: &str, reference: &'a Reference) -> Vec<&'a str> {
    let is_group = |path: &str| reference.keys().any(|other| other.starts_with(&format!("{path} ")));
    let names = |path: &str| {
        // In the text of a skill, or at the start of a line in a block of code.
        let starts = ["`", "\n"].map(|before| format!("{before}circus {path}"));
        starts.iter().any(|start| text.split(start).skip(1).any(|after| after.starts_with(['`', ' ', '\n'])))
    };
    reference.keys().map(String::as_str).filter(|path| !path.is_empty() && !is_group(path) && !names(path)).collect()
}

/// What is wrong in a skill: a path that is right only on one machine, a place or another skill that does not exist.
fn mistakes(text: &str, skills: &BTreeMap<String, String>) -> Vec<String> {
    const PLACES: [&str; 9] =
        ["agents", "circus", "config", "extensions", "folder", "home", "log", "settings", "state"];
    let fixed = ["~/.", "/home/", "/root/", ":\\Users"].into_iter().filter(|path| text.contains(path));
    let mut mistakes: Vec<_> = fixed.map(|path| format!("a fixed path with {path}")).collect();

    // A `${name}` belongs to the code of an example.
    let text = text.replace("${", "");
    let in_braces = text.split('{').skip(1).filter_map(|after| Some(after.split_once('}')?.0));
    let names = in_braces.filter(|name| !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase()));
    mistakes.extend(names.filter(|name| !PLACES.contains(name)).map(|name| format!("an unknown place {{{name}}}")));

    let others = text.split("`circus --skill ").skip(1).map(|after| after.split('`').next().unwrap());
    // The manual for extensions has `notes` as its example.
    let unknown = others.filter(|words| !words.starts_with(['<', 'n']) && !skills.contains_key(*words));
    mistakes.extend(unknown.map(|words| format!("an unknown skill {words}")));
    mistakes
}

#[test]
fn the_skills_name_every_command_and_only_what_exists() {
    let reference = reference();
    let skills = skills();
    let all = skills.values().map(String::as_str).collect::<Vec<_>>().join("\n");
    assert_eq!(unnamed(&all, &reference), Vec::<&str>::new(), "add these commands to the skill of their extension");
    let errors: Vec<_> = skills
        .iter()
        .flat_map(|(words, text)| {
            let found = mistakes(text, &skills).into_iter().map(move |mistake| format!("--skill {words}: {mistake}"));
            check_markdown(&format!("--skill {words}"), text, &reference).into_iter().chain(found)
        })
        .collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));

    let without_close = all.replace("`circus agents close", "`circus agents end");
    assert_eq!(unnamed(&without_close, &reference), ["agents close"]);
    for bad in [
        "See ~/.circus/a",
        "In /home/ada/a",
        "`{nowhere}/a`",
        "Read `circus --skill wrong`",
        "`circus --skill tasks wrong`",
    ] {
        assert_eq!(mistakes(bad, &skills).len(), 1, "{bad}");
    }
    let good =
        "`{log}`, `${text}`, `circus --skill tasks`, `circus --skill extensions interface`, `circus --skill <name>`";
    assert_eq!(mistakes(good, &skills), Vec::<String>::new());
}

#[test]
fn checker_catches_drift_without_treating_program_arguments_as_hc_flags() {
    let reference = reference();
    for good in [
        "circus machine add --via 'ssh -p 2222 host' --name box",
        "circus run --bg pi --provider whatever",
        "circus browser --auto-connect tab",
        "circus exec --on box git diff --stat",
        "circus file read --on box /srv/app/a.rs --limit 10",
        "circus send review 'check circus nonsense --not-an-hc-flag'",
        "--via",
        "--old X --new Y",
        "HC_SESSION=scratch circus ls",
        "printf hello | circus exec -i cat",
    ] {
        assert!(check_span(good, &reference).is_ok(), "{good}");
    }
    for bad in [
        "circus made-up",
        "circus machine nope",
        "circus run --bgg pi",
        "circus ls --via box",
        "circus --agent-help",
        "--agent-help",
        "--old X --typo Y",
    ] {
        assert!(check_span(bad, &reference).is_err(), "{bad}");
    }
    let errors =
        check_markdown("README.md", "prose circus nonsense\n`circus nope`\n```sh\ncircus ls --oops\n```", &reference);
    assert_eq!(errors.len(), 2);
    assert!(errors[0].starts_with("README.md:2:"));
    assert!(errors[1].starts_with("README.md:4:"));
}
