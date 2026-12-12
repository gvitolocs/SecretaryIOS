//! `lagent device install|grant|grant-check|grant-done|history` (Lucina only): installs
//! on a leased device (the owner's iPhone). `ls`, `lease` and `release` are the
//! pipeline's ([`super::pipe`]). The holder is `--holder`, else the calling session.
//! The app is `--app`, else the device's own one (`SecretaryIOS`).

use clap::Args;
use lucina_agents::device::DEFAULT_APP;
use serde_json::{json, Value};

use super::pipe::session;
use super::{s, table, CmdError, Output};
use crate::client::{Client, ClientError};

#[derive(Args, Debug)]
pub struct InstallArgs {
    pub device: String,
    /// The app: `SecretaryIOS`, or one the device lists beside it (iphone: `CardRailsIOS`, test builds only)
    #[arg(long)]
    pub app: Option<String>,
    /// The commit (default, and the only choice for a main install: origin/main's tip)
    #[arg(long)]
    pub commit: Option<String>,
    /// A test build of a branch: needs your lease and --approval
    #[arg(long)]
    pub test: bool,
    /// The owner's go from Lucina (`lucina-rs decide --impact high`), naming the sha8, your session or workspace
    #[arg(long)]
    pub approval: Option<String>,
    /// Check everything (the executor too), install nothing
    #[arg(long)]
    pub dry_run: bool,
    /// With --dry-run: build too
    #[arg(long)]
    pub build: bool,
    /// For the deploy ledger
    #[arg(long)]
    pub note: Option<String>,
    #[arg(long)]
    pub holder: Option<String>,
    #[arg(long)]
    pub workspace: Option<String>,
}

#[derive(Args, Debug)]
pub struct GrantArgs {
    pub device: String,
    /// The app: `SecretaryIOS`, or one the device lists beside it (iphone: `CardRailsIOS`)
    #[arg(long)]
    pub app: Option<String>,
    /// The commit the test run builds
    #[arg(long)]
    pub commit: String,
    /// Needed unless the commit is origin/main's tip; for another app it is always needed
    #[arg(long)]
    pub approval: Option<String>,
    #[arg(long)]
    pub holder: Option<String>,
    #[arg(long)]
    pub workspace: Option<String>,
}

#[derive(Args, Debug)]
pub struct GrantDoneArgs {
    pub device: String,
    pub grant: String,
    #[arg(long)]
    pub exit: i32,
    #[arg(long, default_value = "")]
    pub command: String,
    #[arg(long)]
    pub dirty: bool,
}

fn api(e: ClientError) -> CmdError {
    match e {
        ClientError::Api { code, message, .. } => CmdError::new(&code, message),
        other => other.into(),
    }
}

fn sha8(v: &Value) -> String {
    s(v).chars().take(8).collect()
}

pub async fn install(client: &Client, a: &InstallArgs) -> Result<Output, CmdError> {
    let app = a.app.as_deref().unwrap_or(DEFAULT_APP);
    if app != DEFAULT_APP && !a.test {
        return Err(CmdError::new(
            "DEVICE_INVALID",
            format!("--app {app} is a test build only: add --test and --approval <decision id>, the owner's go naming {app} and the commit"),
        ));
    }
    let mut body = json!({
        "holder": a.holder.clone().unwrap_or_else(session), "workspaceId": a.workspace,
        "commit": a.commit, "test": a.test, "approval": a.approval, "dryRun": a.dry_run, "build": a.build, "note": a.note,
    });
    if app != DEFAULT_APP {
        body["app"] = json!(app);
    }
    let v = client
        .post(&format!("/devices/{}/install", a.device), &body)
        .await
        .map_err(api)?;
    // An app besides the device's own is worth naming; without --app the line is what it was.
    let of = if app == DEFAULT_APP {
        String::new()
    } else {
        format!(" of {app}")
    };
    let text = if v["dryRun"] == true {
        let built = if v["executor"]["built"] == false {
            " (not built: add --build)"
        } else {
            ""
        };
        format!(
            "dry run OK: {} {}{of} would go on {}{built}\nlog {}",
            s(&v["kind"]),
            sha8(&v["commit"]),
            a.device,
            s(&v["log"])
        )
    } else {
        let appex: Vec<String> = v["appex"].as_array().into_iter().flatten().map(s).collect();
        let rec = v["deployGuard"]
            .as_str()
            .map(|r| format!("\n{r}"))
            .unwrap_or_default();
        format!(
            "installed {} {}{of} on {}; extensions: {}{rec}\nlog {}",
            s(&v["kind"]),
            sha8(&v["commit"]),
            a.device,
            appex.join(", "),
            s(&v["log"])
        )
    };
    Ok(Output {
        text,
        json: Some(v),
    })
}

pub async fn grant(client: &Client, a: &GrantArgs) -> Result<Output, CmdError> {
    let mut body = json!({"holder": a.holder.clone().unwrap_or_else(session), "workspaceId": a.workspace, "commit": a.commit, "approval": a.approval});
    if let Some(app) = a.app.as_deref().filter(|app| *app != DEFAULT_APP) {
        body["app"] = json!(app);
    }
    let v = client
        .post(&format!("/devices/{}/grants", a.device), &body)
        .await
        .map_err(api)?;
    let id = s(&v["grant"]["id"]);
    let sha = sha8(&v["grant"]["commit"]);
    let text = match v["grant"]["app"].as_str().filter(|app| *app != DEFAULT_APP) {
        // Nothing of another app is on the phone: ios-install builds the commit for the run.
        Some(app) => format!(
            "grant {id} for a {app} test run of {sha} (one use, 1 h): on the Mac, ios-install exec --grant {id} -- [-only-testing:CardRailsTests[/Class[/method]]]; ios-install builds {sha} itself and picks the project, the scheme and the phone"
        ),
        None => format!(
            "grant {id} for a test run of {sha} (one use, 1 h): on the Mac, from that checkout: ios-install exec --grant {id} -- xcodebuild test …"
        ),
    };
    Ok(Output {
        text,
        json: Some(v),
    })
}

pub async fn grant_check(client: &Client, device: &str, grant: &str) -> Result<Output, CmdError> {
    let v = client
        .get(&format!("/devices/{device}/grants/{grant}"))
        .await
        .map_err(api)?;
    let text = format!(
        "grant {grant}: ok ({} {})",
        s(&v["grant"]["kind"]),
        s(&v["grant"]["commit"])
    );
    Ok(Output {
        text,
        json: Some(v),
    })
}

pub async fn grant_done(client: &Client, a: &GrantDoneArgs) -> Result<Output, CmdError> {
    let body = json!({"exit": a.exit, "command": a.command, "dirty": a.dirty});
    let v = client
        .post(
            &format!("/devices/{}/grants/{}/done", a.device, a.grant),
            &body,
        )
        .await
        .map_err(api)?;
    Ok(Output {
        text: format!("recorded the test run of grant {}", a.grant),
        json: Some(v),
    })
}

pub async fn history(client: &Client, device: &str, limit: usize) -> Result<Output, CmdError> {
    let v = client
        .get(&format!("/devices/{device}/history?limit={limit}"))
        .await
        .map_err(api)?;
    let rows: Vec<Vec<String>> = v["history"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            vec![
                s(&h["at"]),
                s(&h["event"]),
                h["app"].as_str().unwrap_or("").into(),
                h["kind"].as_str().unwrap_or("").into(),
                sha8(&h["commit"]),
                s(&h["holder"]),
            ]
        })
        .collect();
    Ok(Output {
        text: table(&["AT", "EVENT", "APP", "KIND", "COMMIT", "HOLDER"], &rows),
        json: Some(v),
    })
}

/// For `lagent device ls`: what agentd last installed.
pub fn installed_text(i: &Value) -> String {
    if i.is_null() {
        return "-".into();
    }
    format!("{} {} ({})", s(&i["kind"]), sha8(&i["commit"]), s(&i["at"]))
}
