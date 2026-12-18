//! Unit tests for `src/welcome.rs`. Compiled as its `tests` module through the `#[path]` there, so
//! they reach private items.

use crossterm::event::KeyEvent;

use super::*;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("quantika-welcome-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

#[test]
fn it_finds_repositories_but_not_hidden_nested_or_deep_ones() {
    let home = temp_dir("repos");
    for repo in [
        "code/app",
        "code/app/vendor/lib",
        ".hidden/x",
        "a/b/c",
        "a/b/c2/d",
        "notes",
    ] {
        fs::create_dir_all(home.join(repo)).unwrap();
    }
    for repo in [
        "code/app",
        "code/app/vendor/lib",
        ".hidden/x",
        "a/b/c",
        "a/b/c2/d",
    ] {
        fs::create_dir_all(home.join(repo).join(".git")).unwrap();
    }
    let mut found = Vec::new();
    find_repos(&home, DEPTH, &mut found);
    found.sort();
    assert_eq!(found, [home.join("a/b/c"), home.join("code/app")]);
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn typing_filters_projects_or_completes_a_path() {
    let home = temp_dir("candidates");
    for dir in ["code/app", "code/apple", "code/.hidden", "notes"] {
        fs::create_dir_all(home.join(dir)).unwrap();
    }
    fs::write(home.join("code/apricot.txt"), "").unwrap();
    let app = home.join("code/app");
    let projects = vec![(app.clone(), "recent"), (home.join("notes"), "git")];
    let folders = |text: &str| -> Vec<(PathBuf, &str)> { candidates(text, &projects, &home) };

    assert_eq!(folders(""), projects);
    assert_eq!(folders("pp"), [(app.clone(), "recent")]);
    assert_eq!(folders("code app"), [(app.clone(), "recent")]);
    assert_eq!(
        folders("~/code/"),
        [
            (home.join("code"), ""),
            (app.clone(), "recent"),
            (home.join("code/apple"), ""),
        ]
    );
    assert_eq!(
        folders("~/code/ap"),
        [(app.clone(), "recent"), (home.join("code/apple"), "")]
    );
    assert_eq!(folders("~/code/."), [(home.join("code/.hidden"), "")]);
    let absolute = format!("{}/no", home.display());
    assert_eq!(folders(&absolute), [(home.join("notes"), "git")]);
    assert!(folders("~/nothing/").is_empty());
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn keys_stop_short_of_the_more_row_and_tab_completes_the_folder() {
    let home = temp_dir("keys");
    let with = |projects| {
        let folder = Some(home.join("projects"));
        let mut welcome = Welcome::new(home.clone(), home.join("config.json"), folder);
        welcome.projects = projects;
        welcome.refilter();
        welcome
    };
    let mut welcome = with(Vec::new());
    assert_eq!(welcome.rows, [Row::Nothing]);
    welcome.step(1);
    assert_eq!(welcome.list.selected(), Some(0));

    // Past the folders that fit, a row says how many more there are, and is never selected.
    let many: Vec<_> = (0..FOLDER_ROWS + 2)
        .map(|n| (home.join(n.to_string()), "git"))
        .collect();
    let mut welcome = with(many);
    assert_eq!(welcome.rows[FOLDER_ROWS], Row::More(2));
    welcome.step(100);
    assert_eq!(welcome.list.selected(), Some(FOLDER_ROWS - 1));

    fs::create_dir_all(home.join("code/app")).unwrap();
    let mut welcome = with(vec![(home.join("code"), "git")]);
    welcome.complete();
    assert_eq!(welcome.input.text(), "~/code/");
    welcome.step(1);
    welcome.complete();
    assert_eq!(welcome.input.text(), "~/code/app/");
    assert_eq!(
        welcome.open(),
        Break(Some(home.join("code/app"))),
        "Enter opens the folder itself"
    );
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn the_first_time_it_asks_where_projects_go_and_new_ones_go_there() {
    let home = temp_dir("first");
    let config = home.join(".config/quantika/config.json");
    session::save_config(&config, &json!({"theme": "Netrunner"})).unwrap();
    fs::write(
        home.join(".config/user-dirs.dirs"),
        "# made by a desktop\nXDG_DOCUMENTS_DIR=\"$HOME/Documentos\"\n",
    )
    .unwrap();
    let key = |code| Event::Key(KeyEvent::from(code));
    let mut welcome = Welcome::new(home.clone(), config.clone(), None);
    assert!(welcome.asking);
    assert_eq!(welcome.input.text(), "~/Documentos/quantika");
    // Somewhere it can't be: it says so and asks again.
    fs::write(home.join("file"), "").unwrap();
    welcome.input = LineInput::new("~/file/x");
    assert_eq!(welcome.handle(key(KeyCode::Enter)), Continue(()));
    assert!(welcome.asking && welcome.message.is_some());

    welcome.input = LineInput::new("~/Documentos/quantika");
    assert_eq!(welcome.handle(key(KeyCode::Enter)), Continue(()));
    let folder = home.join("Documentos/quantika");
    assert!(!welcome.asking && folder.is_dir());
    let saved = session::load_config(&config);
    assert_eq!(saved[PROJECTS], json!(folder));
    assert_eq!(saved["theme"], "Netrunner", "the other settings stay");

    // A name that isn't a project's starts one, and a path or a hidden name doesn't.
    for (text, starts) in [
        ("", false),
        ("my algo", true),
        ("~/x", false),
        (".x", false),
    ] {
        welcome.input = LineInput::new(text);
        assert_eq!(welcome.new_project().is_some(), starts, "{text}");
    }
    welcome.input = LineInput::new("my algo");
    welcome.refilter();
    assert_eq!(welcome.rows, [Row::New(folder.join("my algo"))]);
    let opened = Break(Some(folder.join("my algo")));
    assert_eq!(welcome.handle(key(KeyCode::Enter)), opened);
    // With a folder for its strategies, and rules for its agents that name Quantika's source.
    assert!(folder.join("my algo/strategies").is_dir());
    let rules = fs::read_to_string(folder.join("my algo/AGENTS.md")).unwrap();
    assert!(rules.contains("never commit, push or open a pull request"));
    let example = (rules.lines())
        .find_map(|line| {
            line.strip_prefix("- ")?
                .strip_suffix(": one to start from.")
        })
        .unwrap();
    assert!(Path::new(example).is_file(), "{example}");
    let claude = fs::read_to_string(folder.join("my algo/CLAUDE.md")).unwrap();
    assert_eq!(claude, "@AGENTS.md\n");

    // The next time it doesn't ask, and lists it.
    let mut welcome = Welcome::new(home.clone(), config, Some(folder.clone()));
    assert!(!welcome.asking);
    assert_eq!(
        welcome.rows,
        [Row::Folder(folder.join("my algo"), "project")]
    );
    let ctrl_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
    let _ = welcome.handle(Event::Key(ctrl_p));
    assert!(welcome.asking, "Ctrl+P asks again");
    assert_eq!(welcome.handle(key(KeyCode::Esc)), Continue(()));
    assert!(!welcome.asking);
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn the_logo_draws() {
    assert!(media::svg(LOGO, Size::new(40, LOGO_ROWS)).is_ok());
}
