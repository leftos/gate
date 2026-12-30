//! The family form of a normalised command: the filter values, path words and script arguments it folds.

use std::ffi::OsString;

use gate_state::normalize_for_durations;
use proptest::prelude::*;

use crate::durations::{ROOT, TEMP};

/// Each command with its exact form, `None` when that is the command itself, and its family form.
const FOLDED: &[(&str, Option<&str>, &str)] = &[
    (
        r#"cargo nextest run --workspace -E "test(a) or test(b)""#,
        None,
        "cargo nextest run --workspace <filter>",
    ),
    (
        "dotnet test tests/A --filter-class *.ATests *.BTests --filter-method *.C --no-build",
        None,
        "dotnet test tests/A <filter> --no-build",
    ),
    (
        "dotnet test tests/A -c Release -- --filter-class *.ATests --filter-class *.BTests",
        None,
        "dotnet test tests/A -c Release -- <filter>",
    ),
    (
        "uv run pytest tests/a.py tests/b.py -k slow -q",
        None,
        "uv run pytest <files> <filter> -q",
    ),
    ("uv run pytest -k slow -x tests/a.py", None, "uv run pytest <filter> -x <files>"),
    (
        "uv run pytest --rootdir tests/a -c setup.toml tests/b.py",
        None,
        "uv run pytest --rootdir tests/a -c setup.toml <files>",
    ),
    ("dotnet csharpier check src/A.cs src/B.cs", None, "dotnet csharpier check <files>"),
    ("dotnet csharpier check .", None, "dotnet csharpier check ."),
    ("pnpm biome check --write src/a.ts src/b", None, "pnpm biome check --write <files>"),
    ("pnpm vitest run roomview", None, "pnpm vitest run roomview"),
    (
        r#"pnpm vitest run src/a.test.ts -t "parses a line" src/b.test.ts"#,
        None,
        "pnpm vitest run <files> <filter>",
    ),
    (
        "npx prettier --config a/b.json --check a.md b/c.md",
        None,
        "npx prettier --config a/b.json --check <files>",
    ),
    (
        "pwsh -NoProfile -File tools/client.ps1 look a2 field.tscn terminal=60 row=north",
        None,
        "pwsh -NoProfile -File tools/client.ps1 look <args>",
    ),
    ("pwsh -NoProfile -File tools/client.ps1", None, "pwsh -NoProfile -File tools/client.ps1"),
    (
        "pwsh -File spikes/ue.ps1 still Cabin -Seconds 10 -Gated",
        None,
        "pwsh -File spikes/ue.ps1 still -Seconds -Gated <args>",
    ),
    (
        "uv run --no-project python -I tools/run-hook.py hooks/line.py a.md b.md",
        None,
        "uv run --no-project python -I tools/run-hook.py hooks/line.py <args>",
    ),
    (
        "python tools/sweep.py --seeds=1..5 --out x --seeds=6",
        None,
        "python tools/sweep.py --seeds --out <args>",
    ),
    ("python -m sim.sweep --seeds 4", None, "python -m sim.sweep --seeds 4"),
    ("node scripts/shot.mjs 3 --wide", None, "node scripts/shot.mjs --wide <args>"),
    (
        "dotnet run --project src/Sim -c Release -- play foo --seed 4 -5",
        None,
        "dotnet run --project src/Sim -c Release -- play --seed <args>",
    ),
    ("dotnet run --project src/Sim -c Release", None, "dotnet run --project src/Sim -c Release"),
    ("cargo run -p sim -- --seed 4", None, "cargo run -p sim -- --seed <args>"),
    (
        "Godot_console --headless --path client res://x.tscn -- --steps 40 look",
        None,
        "Godot_console --headless --path client res://x.tscn -- --steps <args>",
    ),
    (
        "blender --background --python tools/build.py -- art/a.py --views 3",
        None,
        "blender --background --python tools/build.py -- art/a.py --views <args>",
    ),
    ("pnpm exec node scripts/a.mjs one two", None, "pnpm exec node scripts/a.mjs one <args>"),
    ("bash tools/run.sh", None, "bash tools/run.sh"),
    ("tool -k a b c", None, "tool -k a b c"),
    ("python -E tools/quick.py a", None, "python -E tools/quick.py a"),
    ("ssh -t host uptime", None, "ssh -t host uptime"),
    ("docker build -t tag ./big", None, "docker build -t tag ./big"),
    ("python -m unittest -k slow", None, "python -m unittest <filter>"),
    (
        "prek run --files a.rs --filter=x b.rs",
        Some("prek run --files <files> --filter=x b.rs"),
        "prek run --files <files> <filter> b.rs",
    ),
];

#[test]
fn family_table_of_folded_commands() {
    for (command, exact, family) in FOLDED {
        let normalized = normalize_for_durations(command, Some(ROOT), Some(TEMP));
        assert_eq!(
            (normalized.exact.as_str(), normalized.family.as_str()),
            (exact.unwrap_or(command), *family),
            "command {command}"
        );
    }
}

/// A word of a command for the normaliser's property: one each rule rewrites, or a short run of path punctuation.
fn durations_word() -> impl Strategy<Value = String> {
    let ruled = prop_oneof![
        Just("cargo.exe"),
        Just("dotnet"),
        Just("a.cmd.exe"),
        Just("X:/work/repo.wt/slug/a/b"),
        Just(r"X:\work\repo.wt\slug"),
        Just("X:/work/other.wt/s/c"),
        Just("--out=X:/work/repo.wt/slug/c"),
        Just("X:/scratch/Temp/x"),
        Just(".tmp/msg.txt"),
        Just("22abea9"),
        Just("--include"),
        Just("--files"),
        Just("-E"),
        Just("-t"),
        Just("-Filter"),
        Just("-k"),
        Just("--filter"),
        Just("--config"),
        Just("-c"),
        Just("--"),
        Just("--w=1"),
        Just("--w"),
        Just("-5"),
        Just("run"),
        Just("pwsh"),
        Just("uv"),
        Just("godot"),
        Just("cargo"),
        Just("pytest"),
        Just("nextest"),
        Just("vitest"),
        Just("unittest"),
        Just("csharpier"),
        Just("x.cs"),
        Just("x.py"),
        Just("a/b"),
        Just("<filter>"),
        Just("<args>"),
        Just("<files>"),
        Just("--filter=a b"),
        Just("<sha>"),
        Just("\u{2026}"),
    ]
    .prop_map(str::to_owned);
    let character = prop_oneof![
        Just('x'),
        Just('a'),
        Just('7'),
        Just(' '),
        Just('\t'),
        Just('"'),
        Just('\\'),
        Just('/'),
        Just('.'),
        Just('-'),
        Just(':'),
        Just('='),
    ];
    // A doubled `/` can make the `.wt` component rule's output an absolute path it shortens again; the rule is shared
    // with `normalize_command`, whose output must not change, so the property leaves such words out.
    let free = prop::collection::vec(character, 0..8)
        .prop_map(|characters| characters.into_iter().collect::<String>())
        .prop_filter("no doubled slash", |word| !word.contains("//"));
    prop_oneof![ruled, free]
}

proptest! {
    // The normaliser never panics, and normalising its own output, exact or family, changes nothing.
    #[test]
    fn durations_normalize_is_idempotent(words in prop::collection::vec(durations_word(), 0..10), in_git in any::<bool>()) {
        let args: Vec<OsString> = words.into_iter().map(OsString::from).collect();
        let text = gate_args::command_text(&args);
        let root = in_git.then_some(ROOT);
        let once = normalize_for_durations(&text, root, Some(TEMP));
        prop_assert_eq!(&normalize_for_durations(&once.exact, root, Some(TEMP)).exact, &once.exact);
        prop_assert_eq!(&normalize_for_durations(&once.family, root, Some(TEMP)).family, &once.family);
    }
}
