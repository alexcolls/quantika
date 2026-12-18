use super::*;
use crossterm::event::KeyModifiers;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

fn catalog(name: &str) -> (std::path::PathBuf, Catalog) {
    let home = std::env::temp_dir().join(format!("quantika-form-{name}-{}", std::process::id()));
    let catalog = Catalog::open(&home).unwrap();
    (home, catalog)
}

/// Clears the field with the focus and types `text`.
fn retype(form: &mut Form, text: &str) {
    form.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for c in text.chars() {
        form.on_key(key(KeyCode::Char(c)));
    }
}

fn screen(form: &Form) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal.draw(|frame| drop(draw(frame, form))).unwrap();
    let buffer = terminal.backend().buffer();
    (buffer.content.chunks(100))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_spec_goes_into_its_fields_and_comes_back_as_the_same_words() {
    let spec = "sma_cross --symbols SPY,QQQ --interval 1h --from 2024-01-02 --cash 5000 \
                --short fast=5 --fee-unit 0.01";
    let form = Form::new(Kind::Backtest, spec, commands::infos());
    assert!(
        form.more,
        "cash and short are under More options, which open"
    );
    let made = form.words();
    assert_eq!(
        made,
        words(
            "sma_cross --symbols SPY,QQQ --interval 1h --from 2024-01-02 fast=5 --cash 5000 \
             --short --fee-unit 0.01"
        )
    );
    assert!(commands::parse_spec(&made).is_ok());
    // Neither --paper nor --mainnet: the venue's test account.
    let test = Form::new(
        Kind::Live,
        "sma_cross --symbols binance:BTCUSDT",
        commands::infos(),
    );
    let mode = test.fields.iter().find(|field| field.part == Part::Mode);
    assert_eq!(mode.map(Field::value), Some("Test account"));
    assert_eq!(
        test.words(),
        words("sma_cross --symbols binance:BTCUSDT --interval 1m")
    );
    // --paper: Quantika's own simulator.
    let live = Form::new(
        Kind::Live,
        "sma_cross --symbols binance:BTCUSDT --paper",
        commands::infos(),
    );
    let mode = live.fields.iter().find(|field| field.part == Part::Mode);
    assert_eq!(mode.map(Field::value), Some("Simulator"));
    assert!(!live.more);
    assert_eq!(
        live.words(),
        words("sma_cross --symbols binance:BTCUSDT --interval 1m --paper")
    );
}

#[test]
fn another_strategy_brings_its_parameters_and_a_changed_one_is_said() {
    let mut form = Form::new(Kind::Backtest, "buy_hold --symbols SPY", commands::infos());
    assert_eq!(form.words(), words("buy_hold --symbols SPY --interval 1d"));
    form.on_key(key(KeyCode::Right));
    assert_eq!(form.words(), words("sma_cross --symbols SPY --interval 1d"));
    let fast = (form.rows().iter())
        .position(|row| matches!(row, Row::Field(at) if form.fields[*at].label == "fast"))
        .unwrap();
    form.click(fast);
    retype(&mut form, "5");
    assert_eq!(
        form.words(),
        words("sma_cross --symbols SPY --interval 1d fast=5")
    );
    assert_eq!(form.on_key(key(KeyCode::Enter)), Outcome::Submit);
    assert_eq!(form.on_key(key(KeyCode::Esc)), Outcome::Cancel);
}

#[test]
fn a_mistake_stays_in_the_form_under_its_field() {
    let (home, catalog) = catalog("mistake");
    let mut form = Form::new(
        Kind::Backtest,
        "sma_cross --symbols SPY --from 2024-13-01",
        commands::infos(),
    );
    assert_eq!(form.check(&catalog), None);
    let at = |form: &Form| form.error.as_ref().and_then(|(at, _)| *at).unwrap();
    assert_eq!(form.fields[at(&form)].label, "From");
    assert_eq!(form.rows()[form.focus], Row::Field(at(&form)));
    assert!(screen(&form).contains("✗ --from: 2024-13-01 isn't a YYYY-MM-DD date"));

    // The focus is on From, to fix it. Then it's the bars that are missing, under Symbols.
    retype(&mut form, "2024-01-02");
    assert_eq!(form.check(&catalog), None);
    assert_eq!(form.fields[at(&form)].label, "Symbols");
    assert!(screen(&form).contains("✗ no 1d bars of SPY: fetch them in Data (n)"));

    // A mainnet run without its limits unfolds More options, to the budget.
    let mut live = Form::new(
        Kind::Live,
        "sma_cross --symbols binance:BTCUSDT --mainnet",
        commands::infos(),
    );
    assert!(!live.more);
    assert_eq!(live.check(&catalog), None);
    assert!(live.more);
    assert_eq!(live.fields[at(&live)].label, "Budget");
    retype(&mut live, "1000");
    live.on_key(key(KeyCode::Down));
    retype(&mut live, "100");
    assert_eq!(
        live.check(&catalog),
        Some(words(
            "sma_cross --symbols binance:BTCUSDT --interval 1m --mainnet --budget 1000 \
             --max-drawdown 100"
        ))
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_projects_strategies_show_their_parameters_once_built() {
    let info = |params| Info {
        name: "zscore",
        about: "far from its mean",
        params,
    };
    let with = |params| {
        let mut all = commands::infos();
        all.push(info(params));
        all
    };
    // Unbuilt, its parameters are unknown: one given goes in Other.
    let spec = "zscore --symbols SPY --interval 1d window=50";
    let mut form = Form::new(Kind::Backtest, spec, with(&[]));
    assert_eq!(form.words(), words(spec));
    form.on_key(key(KeyCode::Down));
    retype(&mut form, "QQQ");
    form.learn(with(&[("window", 100.0), ("z", 2.0)]));
    assert_eq!(
        form.words(),
        words("zscore --symbols QQQ --interval 1d window=50")
    );
    let shown = screen(&form);
    assert!(shown.contains("window") && shown.contains("far from its mean"));
    let Row::Field(at) = form.rows()[form.focus] else {
        panic!("the focus left its field");
    };
    assert_eq!(form.fields[at].label, "Symbols");
}
