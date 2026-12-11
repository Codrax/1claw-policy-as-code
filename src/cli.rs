// claw-plan on the command line (and in CI).
//
//   claw-plan plan    [-f 1claw.yaml]     diff, exit 2 when there are changes
//   claw-plan apply   [--auto-approve]    make 1Claw match the file
//   claw-plan import  [-o FILE]           write the file from what's live
//   claw-plan lint    [-f FILE]           offline checks
//   claw-plan who     [-f FILE]           access matrix from the file

use crate::api::{Client, Credentials, DEFAULT_BASE_URL};
use crate::lint;
use crate::model::{self, Config, FILE_NAME, Live};
use crate::plan::{self, Applied, Plan};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

const HELP: &str = "claw-plan: 1Claw vaults, agents and policies as a YAML file

usage:
  claw-plan [FILE|DIR]                    open the app
  claw-plan plan   [-f FILE] [options]    show what apply would change
      --md FILE         also write the plan as markdown
      --no-color
  claw-plan apply  [-f FILE] [options]    make 1Claw match the file
      --auto-approve    don't ask
      --keys-out FILE   write new agent keys here (0600) instead of printing them
  claw-plan import [-o FILE]              write a file from the live org
  claw-plan lint   [-f FILE] [--strict]   offline checks (--strict: warnings fail too)
  claw-plan who    [-f FILE]              who can do what, from the file (offline)

FILE defaults to ./1claw.yaml; a directory means DIR/1claw.yaml.
Needs ONECLAW_API_KEY (ONECLAW_BASE_URL to point elsewhere).

exit codes: 0 no changes / ok, 1 error, 2 plan has changes";

fn flag(args: &[String], names: &[&str]) -> Option<String> {
    args.iter().position(|a| names.contains(&a.as_str())).and_then(|i| args.get(i + 1).cloned())
}

fn has(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn fail(e: &str) -> i32 {
    eprintln!("claw-plan: {e}");
    1
}

/// -f FILE, a directory, or ./1claw.yaml (./1claw.yml works too)
pub fn resolve(p: Option<&str>) -> PathBuf {
    let p = PathBuf::from(p.unwrap_or("."));
    if p.is_dir() {
        let yml = p.join("1claw.yml");
        if !p.join(FILE_NAME).exists() && yml.exists() {
            return yml;
        }
        return p.join(FILE_NAME);
    }
    p
}

pub fn client() -> Result<Client, String> {
    let key = std::env::var("ONECLAW_API_KEY").ok().filter(|k| !k.trim().is_empty());
    #[cfg(feature = "gui")]
    let key = key.or_else(|| {
        let s = crate::config::Settings::load();
        (!s.api_key.is_empty()).then_some(s.api_key)
    });
    let key = key.ok_or("no api key: set ONECLAW_API_KEY")?;
    let base = std::env::var("ONECLAW_BASE_URL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| DEFAULT_BASE_URL.into());
    let mut c = Client::new(Credentials::new(&base, &key));
    c.login()?;
    Ok(c)
}

fn color() -> bool {
    std::env::var_os("NO_COLOR").is_none() && (std::io::stdout().is_terminal() || std::env::var_os("GITHUB_ACTIONS").is_some())
}

fn append(path: &str, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// load + lint; errors (and with strict, warnings) stop here
fn load(path: &Path, strict: bool) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (cfg, issues) = lint::check(&text, chrono::Utc::now());
    for i in &issues {
        eprintln!("{}: {}", path.display(), i.text());
    }
    if lint::has_errors(&issues) || (strict && !issues.is_empty()) {
        return Err(format!("{} has problems, fix them first", path.display()));
    }
    cfg.ok_or_else(|| "unreadable file".into())
}

fn make_plan(path: &Path) -> Result<(Client, Live, Plan), String> {
    let cfg = load(path, false)?;
    let mut c = client()?;
    let live = plan::fetch(&mut c)?;
    let p = plan::plan(&cfg, &live);
    Ok((c, live, p))
}

pub fn run(args: &[String]) -> Option<i32> {
    let cmd = args.get(1)?.as_str();
    let rest = &args[2..];
    let file = || resolve(flag(rest, &["-f", "--file"]).as_deref());
    Some(match cmd {
        "-h" | "--help" | "help" => {
            println!("{HELP}");
            0
        }
        "-V" | "--version" => {
            println!("claw-plan {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "lint" => {
            let path = file();
            match load(&path, has(rest, "--strict")) {
                Ok(cfg) => {
                    println!("{}: ok ({} vaults, {} agents, {} policies)", path.display(), cfg.vaults.len(), cfg.agents.len(), cfg.policy_count());
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "who" => match load(&file(), false) {
            Ok(cfg) => {
                print!("{}", who(&cfg));
                0
            }
            Err(e) => fail(&e),
        },
        "plan" => {
            let path = file();
            let (_, _, p) = match make_plan(&path) {
                Ok(x) => x,
                Err(e) => return Some(fail(&e)),
            };
            print!("{}", plan::render(&p, color() && !has(rest, "--no-color")));
            let md = plan::markdown(&p, &path.display().to_string());
            if let Ok(s) = std::env::var("GITHUB_STEP_SUMMARY") {
                append(&s, &md);
            }
            if let Some(f) = flag(rest, &["--md"]) {
                let _ = std::fs::write(f, &md);
            }
            if let Ok(o) = std::env::var("GITHUB_OUTPUT") {
                append(&o, &format!("changes={}\nsummary={}\n", p.changes.len(), p.summary()));
            }
            if !p.errors.is_empty() {
                1
            } else if p.is_empty() {
                0
            } else {
                2
            }
        }
        "apply" => apply(&file(), rest),
        "import" => {
            let live = match client().and_then(|mut c| plan::fetch(&mut c)) {
                Ok(l) => l,
                Err(e) => return Some(fail(&e)),
            };
            let text = format!("{}{}", model::HEADER, model::import(&live).to_yaml());
            match flag(rest, &["-o", "--out"]) {
                Some(o) => {
                    if let Err(e) = std::fs::write(&o, text) {
                        return Some(fail(&format!("{o}: {e}")));
                    }
                    eprintln!("wrote {o}: {} vaults, {} agents, {} policies", live.vaults.len(), live.agents.len(), live.policies.len());
                }
                None => print!("{text}"),
            }
            0
        }
        _ => return None,
    })
}

fn apply(path: &Path, rest: &[String]) -> i32 {
    let (mut c, live, p) = match make_plan(path) {
        Ok(x) => x,
        Err(e) => return fail(&e),
    };
    let col = color();
    print!("{}", plan::render(&p, col));
    if !p.errors.is_empty() {
        return fail("the plan has errors, nothing applied");
    }
    if p.is_empty() {
        return 0;
    }
    if !has(rest, "--auto-approve") {
        if !std::io::stdin().is_terminal() {
            return fail("not a terminal, pass --auto-approve to apply without asking");
        }
        print!("\nApply these changes to 1Claw? Only 'yes' is accepted: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        if line.trim() != "yes" {
            println!("Cancelled, nothing changed.");
            return 1;
        }
    }
    println!();
    let done = plan::apply(&mut c, &p, &live, &mut |s| println!("{}", plan::step_line(s)));
    println!("\n{}", done.summary());
    if let Ok(s) = std::env::var("GITHUB_STEP_SUMMARY") {
        let mut md = format!("### claw-plan apply: `{}`\n\n**{}**\n\n", path.display(), done.summary());
        for st in &done.steps {
            md.push_str(&format!("- {}\n", plan::step_line(st)));
        }
        append(&s, &md);
    }
    if !done.keys.is_empty() {
        hand_out_keys(&done, flag(rest, &["--keys-out"]).as_deref());
    }
    i32::from(done.failed())
}

/// New agent keys exist exactly once, in this process. Print them or put them
/// in a 0600 file, never anywhere else.
fn hand_out_keys(done: &Applied, out: Option<&str>) {
    let ci = std::env::var_os("GITHUB_ACTIONS").is_some();
    if ci {
        for (_, k) in &done.keys {
            println!("::add-mask::{k}");
        }
    }
    match out {
        Some(f) => match write_private(Path::new(f), &keys_file(&done.keys)) {
            Ok(_) => println!("\n🔑 {} new agent key(s) written to {f} (0600). They aren't stored anywhere else.", done.keys.len()),
            Err(e) => {
                eprintln!("claw-plan: couldn't write {f}: {e}, printing them instead");
                print_keys(done, ci);
            }
        },
        None => print_keys(done, ci),
    }
}

fn print_keys(done: &Applied, ci: bool) {
    if ci {
        println!("\n🔑 {} agent(s) were created in CI; their keys are masked in the log.", done.keys.len());
        println!("   Use keys-out to keep them, or rotate the key from the dashboard.");
        return;
    }
    println!("\n🔑 New agent keys. They are shown once and not stored anywhere, copy them now:\n");
    for (name, k) in &done.keys {
        println!("  {name}  {k}");
    }
}

/// the access matrix as a text table: R W D L per cell, - for no
pub fn who(cfg: &Config) -> String {
    let m = crate::access::matrix(cfg, chrono::Utc::now());
    if m.columns.is_empty() || m.agents.is_empty() {
        return "no agents or policies in the file\n".into();
    }
    let w = m.agents.iter().map(|a| a.len() + 11).max().unwrap_or(10).max(10);
    let mut s = String::new();
    for (i, (v, p)) in m.columns.iter().enumerate() {
        s.push_str(&format!("{:>w$}  [{}] {v}:{p}\n", "", i + 1));
    }
    s.push_str(&format!("{:<w$}", "agent"));
    for i in 0..m.columns.len() {
        s.push_str(&format!("  {:<7}", format!("[{}]", i + 1)));
    }
    s.push('\n');
    for (r, a) in m.agents.iter().enumerate() {
        let name = if m.inactive[r] { format!("{a} (off)") } else { a.clone() };
        s.push_str(&format!("{name:<w$}"));
        for cell in &m.cells[r] {
            let txt = match cell {
                None => "n/a".to_string(),
                Some(v) => v.iter().zip(["R", "W", "D", "L"]).map(|(v, l)| if v.allowed { l } else { "-" }).collect::<String>(),
            };
            s.push_str(&format!("  {txt:<7}"));
        }
        s.push('\n');
    }
    s.push_str("\nR read  W write  D delete  L list  - no  n/a can't see the vault  (off = disabled or expired)\n");
    s
}

pub fn keys_file(keys: &[(String, String)]) -> String {
    let mut s = String::from("# one-time agent keys from claw-plan apply. move them somewhere safe and delete this file.\n");
    for (n, k) in keys {
        s.push_str(&format!("{}={k}\n", n.to_uppercase().replace(['-', ' ', '.'], "_") + "_KEY"));
    }
    s
}

pub fn write_private(p: &Path, text: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(text.as_bytes())
    }
    #[cfg(not(unix))]
    std::fs::write(p, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_file_names() {
        let s = keys_file(&[("ci-runner".into(), "ocv_x".into())]);
        assert!(s.contains("\nCI_RUNNER_KEY=ocv_x\n"));
    }

    #[test]
    fn who_table() {
        let cfg = Config::parse("vaults:\n  prod:\n    policies:\n      - {agent: ci, path: 'db/**', allow: [read, list]}\nagents:\n  ci: {}\n  old: {active: false, vaults: [dev]}\n").unwrap();
        let t = who(&cfg);
        assert!(t.contains("[1] prod:db/**"));
        assert!(t.lines().any(|l| l.starts_with("ci ") && l.contains("R--L")), "{t}");
        assert!(t.lines().any(|l| l.starts_with("old (off)") && l.contains("n/a")), "{t}");
    }

    #[test]
    fn flags() {
        let a: Vec<String> = ["-f", "x.yaml", "--auto-approve"].iter().map(|s| s.to_string()).collect();
        assert_eq!(flag(&a, &["-f", "--file"]).as_deref(), Some("x.yaml"));
        assert!(has(&a, "--auto-approve"));
        assert!(!has(&a, "--strict"));
    }

    #[cfg(unix)]
    #[test]
    fn private_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let p = std::env::temp_dir().join(format!("claw-plan-test-{}", std::process::id()));
        write_private(&p, "x").unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_file(p);
    }
}
