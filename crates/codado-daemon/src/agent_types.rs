//! Agent types (docs/AGENT_TYPES.md): the built-in ones, the user's (`<config>/agents/*.md`) and a
//! project's (`.codado/agents/*.md`), and the user's decisions about the project's.
//!
//! A project's type does nothing until the user approved that exact file (like the servers of a
//! `.mcp.json`, with the same record of decisions): a cloned repository must not choose models that
//! cost money, or tell agents how to work, unseen. A file that cannot be read is listed with what is
//! wrong with it and stops nothing else.
//!
//! A type only ever takes away: fewer tools, one model instead of another. An agent's permission
//! mode stays its parent's.

use crate::hub::{HubError, HubInner, HubResult, SessionHub};
use crate::mcp::project::{Trust, fingerprint};
use codado_core::agent_type::{AgentType, MAX_FILE, type_name};
use codado_core::protocol::{AgentKind, AgentTypeSource, AgentTypeState, AgentTypeView, AgentTypesResult};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

/// The user's types are in this folder of the config directory.
const USER_DIR: &str = "agents";
/// A project's types are in this folder of it.
const PROJECT_DIR: &str = ".codado/agents";
/// Types named with their description in a lead's context; the names of the rest follow. Choosing
/// among described options gets worse past about this many.
const DESCRIBED: usize = 20;
/// Files looked at in one folder.
const MAX_FILES: usize = 200;
/// The plain kinds: always there, never a file.
const PLAIN: [&str; 3] = ["general", "explore", "explorer"];

/// The built-in types, by family: make, find, check.
static BUILT_IN: LazyLock<Vec<AgentType>> = LazyLock::new(|| {
    [
        include_str!("agent_types/builder.md"),
        include_str!("agent_types/fixer.md"),
        include_str!("agent_types/designer.md"),
        include_str!("agent_types/writer.md"),
        include_str!("agent_types/researcher.md"),
        include_str!("agent_types/analyst.md"),
        include_str!("agent_types/tester.md"),
        include_str!("agent_types/reviewer.md"),
        include_str!("agent_types/fact-checker.md"),
        include_str!("agent_types/editor.md"),
    ]
    .into_iter()
    // A test reads every one of them.
    .filter_map(|text| AgentType::parse(text, "").ok())
    .collect()
});

/// `general` and `explore` as the app lists them: no text of their own.
fn plain_types() -> [AgentType; 2] {
    let t = |name: &str, description: &str, base| AgentType { name: name.into(), description: description.into(), base, ..AgentType::default() };
    [
        t("general", "Any work, with every tool", AgentKind::General),
        t("explore", "Looks things up in the project or on the web, changes nothing", AgentKind::Explore),
    ]
}

/// The folders of types that count for a session, and the record of decisions.
#[derive(Clone)]
struct Places {
    user: PathBuf,
    /// The project's folder of types, and the project it is known by (one for every worktree).
    project: Option<(PathBuf, PathBuf)>,
}

fn places(user: PathBuf, cwd: Option<&str>) -> Places {
    let project = cwd.filter(|c| !c.contains("://")).map(Path::new).and_then(|cwd| {
        let dir = crate::mcp::project::find_up(cwd, |d| d.join(PROJECT_DIR).is_dir())?;
        Some((dir.join(PROJECT_DIR), codado_tools::memory::project_of(&dir)))
    });
    Places { user, project }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md")))
        // A note on what the folder is for, not a type.
        .filter(|p| !p.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("readme")))
        .take(MAX_FILES)
        .collect();
    out.sort();
    out
}

/// What the decision about a file is kept under: its name in the folder. Two files can say the same
/// type name, and each has its own decision.
fn file_key(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Reads one file: the type and what to know about it. A file that is no type comes back `Broken`.
fn read(path: &Path, source: AgentTypeSource, project: Option<&Path>, trust: &Trust) -> AgentTypeView {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut view = AgentTypeView {
        agent_type: AgentType { name: type_name(&stem), ..AgentType::default() },
        source,
        state: AgentTypeState::Broken,
        path: Some(path.display().to_string()),
        fingerprint: None,
        problem: None,
        overridden: false,
    };
    let text = match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => Err("it is not a file".to_owned()),
        Ok(m) if m.len() > MAX_FILE => Err(format!("it is larger than {} KB", MAX_FILE / 1024)),
        Ok(_) => std::fs::read_to_string(path).map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    let parsed = text.and_then(|text| {
        let t = AgentType::parse(&text, &stem)?;
        if PLAIN.contains(&t.name.as_str()) {
            return Err(format!("`{}` is codado's own name; choose another", t.name));
        }
        Ok((t, fingerprint(&text.into())))
    });
    match parsed {
        Err(why) => view.problem = Some(why),
        Ok((t, print)) => {
            view.state = match project.map(|p| trust.decision(p, &file_key(path), &print)) {
                None | Some(Some(true)) => AgentTypeState::Active,
                Some(None) => AgentTypeState::Pending,
                Some(Some(false)) => AgentTypeState::Denied,
            };
            view.agent_type = t;
            view.fingerprint = Some(print);
        }
    }
    view
}

fn built_in() -> impl Iterator<Item = AgentTypeView> {
    plain_types().into_iter().chain(BUILT_IN.iter().cloned()).map(|agent_type| AgentTypeView {
        agent_type,
        source: AgentTypeSource::BuiltIn,
        state: AgentTypeState::Active,
        path: None,
        fingerprint: None,
        problem: None,
        overridden: false,
    })
}

/// Every type: built in, the user's, the project's. Of two that could be used under one name the
/// later one counts: what is closer to the work.
fn all(places: &Places, trust: &Trust) -> Vec<AgentTypeView> {
    let mut out: Vec<AgentTypeView> = built_in().collect();
    let mut add = |v: AgentTypeView| {
        let mut v = v;
        if v.state == AgentTypeState::Active {
            let same = |o: &AgentTypeView| o.state == AgentTypeState::Active && !o.overridden && o.agent_type.name == v.agent_type.name;
            if let Some(twin) = out.iter().find(|o| same(o) && o.source == v.source) {
                v.state = AgentTypeState::Broken;
                v.problem = Some(format!("another file already has the name `{}`: {}", v.agent_type.name, twin.path.as_deref().unwrap_or_default()));
            } else if let Some(o) = out.iter_mut().find(|o| same(o)) {
                o.overridden = true;
            }
        }
        out.push(v);
    };
    for p in files(&places.user) {
        add(read(&p, AgentTypeSource::User, None, trust));
    }
    if let Some((dir, project)) = &places.project {
        for p in files(dir) {
            add(read(&p, AgentTypeSource::Project, Some(project), trust));
        }
    }
    out
}

/// Runs `f` with the places and the decisions off the async threads.
async fn blocking<T: Send + 'static>(hub: &HubInner, cwd: Option<&str>, f: impl FnOnce(&Places, &Trust) -> T + Send + 'static) -> HubResult<T> {
    let (trust, user, cwd) = (hub.agent_type_trust.clone(), hub.config_dir.join(USER_DIR), cwd.map(str::to_owned));
    tokio::task::spawn_blocking(move || f(&places(user, cwd.as_deref()), &trust)).await.map_err(|e| HubError::Internal(e.to_string()))
}

async fn active(hub: &HubInner, cwd: &str) -> Vec<AgentTypeView> {
    let mut v = blocking(hub, Some(cwd), all).await.unwrap_or_default();
    v.retain(|t| !t.overridden);
    v
}

/// What a lead reads about the types the user and the project added; `None` when there are none
/// (the built-in names are in `task`'s description).
pub(crate) async fn context_block(hub: &HubInner, cwd: &str) -> Option<String> {
    render(&active(hub, cwd).await)
}

fn render(types: &[AgentTypeView]) -> Option<String> {
    let own: Vec<&AgentType> =
        types.iter().filter(|t| t.source != AgentTypeSource::BuiltIn && t.state == AgentTypeState::Active).map(|t| &t.agent_type).collect();
    if own.is_empty() {
        return None;
    }
    // One line each, nothing that could close the block.
    let clean = |s: &str| s.replace(['<', '>'], "'");
    let mut lines: Vec<String> = own
        .iter()
        .take(DESCRIBED)
        .map(|t| format!("- {}: {}{}", t.name, clean(&t.description), if t.base == AgentKind::Explore { " (reads only)" } else { "" }))
        .collect();
    if own.len() > DESCRIBED {
        lines.push(format!("Also: {}", own[DESCRIBED..].iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ")));
    }
    Some(format!("<agent_types>\nMore values for `kind` of task, which the user made. Prefer one that fits the job:\n{}\n</agent_types>", lines.join("\n")))
}

/// What `task.kind` names: a type, or a plain `explore` / `general` agent (`None`). The exact name
/// of a type wins over today's other words for the plain kinds (`coder`, `research`, `plan`).
pub(crate) async fn resolve(hub: &HubInner, cwd: &str, asked: &str) -> Result<(AgentKind, Option<AgentType>), String> {
    let name = type_name(asked);
    let plain = codado_tools::task::parse_agent_kind(Some(asked)).ok();
    if name.is_empty() || PLAIN.contains(&name.as_str()) {
        return Ok((plain.unwrap_or_default(), None));
    }
    let types = active(hub, cwd).await;
    pick(&types, &name, plain)
}

/// Before a `task` call is judged: one whose type only reads gets no git worktree, so none is asked
/// about. The tool itself cannot know: a user's own `researcher` may change files.
pub(crate) async fn without_needless_worktree(hub: &HubInner, cwd: &str, input: &mut serde_json::Value) {
    let Some(call) = input.as_object_mut().filter(|c| c.get("worktree") == Some(&true.into())) else { return };
    let Some(kind) = call.get("kind").and_then(serde_json::Value::as_str) else { return };
    if let Ok((AgentKind::Explore, _)) = resolve(hub, cwd, kind).await {
        call.remove("worktree");
        call.remove("carry_changes");
    }
}

fn pick(types: &[AgentTypeView], name: &str, plain: Option<AgentKind>) -> Result<(AgentKind, Option<AgentType>), String> {
    let named = |state| types.iter().find(|t| t.state == state && t.agent_type.name == name);
    if let Some(t) = named(AgentTypeState::Active) {
        return Ok((t.agent_type.base, Some(t.agent_type.clone())));
    }
    if let Some(kind) = plain {
        return Ok((kind, None));
    }
    let known = types.iter().filter(|t| t.state == AgentTypeState::Active).map(|t| t.agent_type.name.as_str()).collect::<Vec<_>>().join(", ");
    let why = if named(AgentTypeState::Pending).is_some() {
        format!("the agent type `{name}` of this project waits for the user's approval (Settings › Agent types)")
    } else if named(AgentTypeState::Denied).is_some() {
        format!("the user refused this project's agent type `{name}`")
    } else if let Some(t) = named(AgentTypeState::Broken) {
        format!("the file of the agent type `{name}` has a mistake: {}", t.problem.as_deref().unwrap_or_default())
    } else {
        format!("there is no agent type `{name}`")
    };
    Err(format!("Error: {why}. Use one of: {known}."))
}

// ---- what the app shows and changes -------------------------------------------------------------

/// Tools a type names that its agents would not have anyway: said, never an error (an MCP server
/// or an opt-in tool may come later).
fn unknown_tools(hub: &HubInner, t: &AgentType) -> Option<String> {
    let has = hub.profiles.tool_names(t.base);
    let odd: Vec<&str> = t.tools.iter().map(String::as_str).filter(|n| *n != "mcp" && !n.starts_with("mcp__") && !has.iter().any(|h| h == n)).collect();
    (!odd.is_empty()).then(|| format!("Its base `{}` has no tool named {}", t.base.as_str(), odd.join(", ")))
}

fn with_notes(hub: &HubInner, mut v: AgentTypeView) -> AgentTypeView {
    if v.problem.is_none() {
        v.problem = unknown_tools(hub, &v.agent_type);
    }
    v
}

async fn list(hub: &HubInner, project: Option<&str>) -> HubResult<AgentTypesResult> {
    let (types, user_dir, project_dir) = blocking(hub, project, |places, trust| {
        (all(places, trust), places.user.display().to_string(), places.project.as_ref().map(|(d, _)| d.display().to_string()))
    })
    .await?;
    let types = types.into_iter().map(|v| with_notes(hub, v)).collect();
    Ok(AgentTypesResult {
        types,
        user_dir,
        project_dir,
        tools: hub.profiles.tool_names(AgentKind::General),
        read_tools: hub.profiles.tool_names(AgentKind::Explore),
    })
}

fn invalid(what: impl Into<String>) -> HubError {
    HubError::Invalid(what.into())
}

/// The folder a save goes to: the user's, or `.codado/agents` of `project` (created when missing).
fn target(places: &Places, project: Option<&Path>) -> Result<(PathBuf, Option<PathBuf>), String> {
    let Some(cwd) = project else { return Ok((places.user.clone(), None)) };
    if let Some((dir, known)) = &places.project {
        return Ok((dir.clone(), Some(known.clone())));
    }
    if !cwd.is_dir() {
        return Err(format!("there is no folder {}", cwd.display()));
    }
    let root = crate::mcp::project::find_up(cwd, |d| d.join(".git").exists()).unwrap_or_else(|| cwd.to_path_buf());
    Ok((root.join(PROJECT_DIR), Some(codado_tools::memory::project_of(&root))))
}

/// The files of the type `name` in `dir`, whatever they are called.
fn files_of(dir: &Path, name: &str, trust: &Trust) -> Vec<PathBuf> {
    files(dir).into_iter().filter(|p| read(p, AgentTypeSource::User, None, trust).agent_type.name == name).collect()
}

/// The one file of `name` a client means: `path` as it was listed (a file of that folder and no
/// other), or without it the only one of that name.
fn file_of(dir: &Path, name: &str, path: Option<&str>, trust: &Trust) -> HubResult<PathBuf> {
    let mut found = files_of(dir, name, trust);
    if let Some(path) = path {
        found.retain(|p| p.display().to_string() == path);
    }
    if found.len() > 1 {
        return Err(invalid(format!("{} files have the name `{name}`: say which one", found.len())));
    }
    found.pop().ok_or_else(|| HubError::NotFound(format!("there is no agent type `{name}` any more; look again")))
}

/// Writes a type the user made or changed. `replaces`: the name it had (`None`: a new one, which
/// must not take a name that is there). One saved in a project counts as approved: the user wrote it.
async fn save(hub: &HubInner, project: Option<String>, replaces: Option<String>, was_at: Option<String>, mut t: AgentType) -> HubResult<AgentTypeView> {
    t.check().map_err(invalid)?;
    if PLAIN.contains(&t.name.as_str()) {
        return Err(invalid(format!("`{}` is codado's own name; choose another", t.name)));
    }
    let _one_at_a_time = hub.agent_type_lock.lock().await;
    let cwd = project.clone();
    let view = blocking(hub, project.as_deref(), move |places, trust| -> Result<AgentTypeView, String> {
        let (dir, known) = target(places, cwd.as_deref().map(Path::new))?;
        let source = if known.is_some() { AgentTypeSource::Project } else { AgentTypeSource::User };
        let old = match replaces.as_deref().map(type_name) {
            Some(n) => match file_of(&dir, &n, was_at.as_deref(), trust) {
                Ok(p) => Some(p),
                // Deleted meanwhile: what the user wrote is saved all the same.
                Err(HubError::NotFound(_)) => None,
                Err(e) => return Err(e.to_string()),
            },
            None => None,
        };
        if let Some(there) = files_of(&dir, &t.name, trust).into_iter().find(|p| Some(p) != old.as_ref()) {
            return Err(format!("there is a type `{}` already ({})", t.name, there.display()));
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        // A folder that leads out of the project (a link in a cloned repository) is not written to.
        if let Some(known) = &known
            // `<folder>/.codado/agents`: of a worktree, that folder is not the one the project is known by.
            && !codado_tools::is_within(&codado_tools::real_path(&dir), &codado_tools::real_path(dir.ancestors().nth(2).unwrap_or(known)))
        {
            return Err(format!("{} leads out of the project", dir.display()));
        }
        // Keeps the file it has while the name stays; a new name gets its own file.
        let path = match &old {
            Some(p) if replaces.as_deref().map(type_name).as_deref() == Some(t.name.as_str()) => p.clone(),
            _ => dir.join(format!("{}.md", t.name)),
        };
        if Some(&path) != old.as_ref() && path.exists() {
            return Err(format!("there is a file {} already", path.display()));
        }
        let text = t.render();
        crate::util::write_atomic(&path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        if let Some(known) = &known {
            trust.set(known, &file_key(&path), &fingerprint(&text.into()), Some(true))?;
        }
        if let Some(old) = old.filter(|o| *o != path) {
            if let Some(known) = &known {
                trust.set(known, &file_key(&old), "", None)?;
            }
            std::fs::remove_file(&old).map_err(|e| format!("saved, but cannot remove the old file {}: {e}", old.display()))?;
        }
        Ok(read(&path, source, known.as_deref(), trust))
    })
    .await?
    .map_err(invalid)?;
    Ok(with_notes(hub, view))
}

async fn delete(hub: &HubInner, project: Option<String>, name: String, path: Option<String>) -> HubResult<()> {
    let _one_at_a_time = hub.agent_type_lock.lock().await;
    let in_project = project.is_some();
    blocking(hub, project.as_deref(), move |places, trust| -> HubResult<()> {
        let dir = match (&places.project, in_project) {
            (Some((dir, _)), true) => dir,
            (None, true) => return Err(HubError::NotFound("this project has no agent types".into())),
            (_, false) => &places.user,
        };
        let path = file_of(dir, &type_name(&name), path.as_deref(), trust)?;
        std::fs::remove_file(&path).map_err(|e| invalid(format!("cannot delete {}: {e}", path.display())))?;
        if let (Some((_, known)), true) = (&places.project, in_project) {
            trust.set(known, &file_key(&path), "", None).map_err(invalid)?;
        }
        Ok(())
    })
    .await?
}

/// The user's decision about a project's type. `path`, `seen`: the file and the content they were
/// shown; a decision about something else is refused.
async fn trust(hub: &HubInner, project: String, name: String, path: Option<String>, allow: Option<bool>, seen: Option<String>) -> HubResult<AgentTypeView> {
    let view = blocking(hub, Some(&project), move |places, trust| -> HubResult<AgentTypeView> {
        let name = type_name(&name);
        let missing = || HubError::NotFound(format!("this project has no agent type `{name}`"));
        let (dir, known) = places.project.as_ref().ok_or_else(missing)?;
        let path = file_of(dir, &name, path.as_deref(), trust)?;
        let now = read(&path, AgentTypeSource::Project, Some(known), trust);
        let print = now.fingerprint.clone().ok_or_else(|| invalid(now.problem.clone().unwrap_or_default()))?;
        if allow.is_some() && seen.as_deref() != Some(print.as_str()) {
            return Err(invalid("the file changed since you looked at it; look again, then decide"));
        }
        trust.set(known, &file_key(&path), &print, allow).map_err(invalid)?;
        // As the list has it: of two files with one name only the first is used.
        let at = path.display().to_string();
        all(places, trust).into_iter().find(|v| v.path.as_ref() == Some(&at)).ok_or_else(missing)
    })
    .await??;
    Ok(with_notes(hub, view))
}

/// The client commands.
impl SessionHub {
    pub async fn list_agent_types(&self, project: Option<&str>) -> HubResult<AgentTypesResult> {
        list(self.inner(), project).await
    }

    pub async fn save_agent_type(&self, project: Option<String>, replaces: Option<String>, path: Option<String>, t: AgentType) -> HubResult<AgentTypeView> {
        save(self.inner(), project, replaces, path, t).await
    }

    pub async fn delete_agent_type(&self, project: Option<String>, name: String, path: Option<String>) -> HubResult<()> {
        delete(self.inner(), project, name, path).await
    }

    pub async fn trust_agent_type(&self, project: String, name: String, path: Option<String>, allow: Option<bool>, seen: Option<String>) -> HubResult<AgentTypeView> {
        trust(self.inner(), project, name, path, allow, seen).await
    }
}

/// The record of decisions, in codado's data folder, which no model can write.
pub(crate) fn new_trust(data_dir: &Path) -> Arc<Trust> {
    Arc::new(Trust::new(data_dir.join("agents").join("trust.json")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trust(dir: &Path) -> Trust {
        Trust::new(dir.join("trust.json"))
    }

    fn write(dir: &Path, file: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
    }

    #[test]
    fn every_built_in_type_is_read_and_short() {
        assert_eq!(BUILT_IN.len(), 10);
        for t in BUILT_IN.iter() {
            assert!(t.instructions.len() < 2_500, "{}: {} characters", t.name, t.instructions.len());
            assert!(!t.result.is_empty() && t.models.is_empty(), "{}", t.name);
            // The text tells how each part of the report is filled, by the name it is looked for.
            for part in &t.result {
                let quoted = format!("under \"{}{}\"", part[..1].to_uppercase(), &part[1..]);
                assert!(t.instructions.contains(&quoted), "{}: {quoted}", t.name);
            }
        }
        let reads: Vec<&str> = BUILT_IN.iter().filter(|t| t.base == AgentKind::Explore).map(|t| t.name.as_str()).collect();
        assert_eq!(reads, ["researcher", "reviewer", "fact-checker"]);
        assert_eq!(render(&built_in().collect::<Vec<_>>()), None, "they cost nothing in a context");
    }

    #[test]
    fn a_projects_type_waits_for_approval_of_its_exact_content() {
        let tmp = tempfile::tempdir().unwrap();
        let (user, dir) = (tmp.path().join("user"), tmp.path().join("p/.codado/agents"));
        let project = tmp.path().join("p");
        let places = Places { user: user.clone(), project: Some((dir.clone(), project.clone())) };
        let t = trust(tmp.path());
        write(&user, "builder.md", "---\ndescription: My builder\n---\nMine.");
        write(&user, "bad.md", "no front matter");
        write(&user, "general.md", "---\ndescription: x\n---\n");
        write(&user, "README.md", "about this folder");
        write(&dir, "deployer.md", "---\ndescription: Ships <b>it\nbase: explore\n---\nShip.");
        let find = |name: &str, source| all(&places, &t).into_iter().find(|v| v.agent_type.name == name && v.source == source).unwrap();

        assert!(find("builder", AgentTypeSource::BuiltIn).overridden && !find("builder", AgentTypeSource::User).overridden);
        let bad = find("bad", AgentTypeSource::User);
        assert!(bad.state == AgentTypeState::Broken && bad.problem.unwrap().contains("---"));
        assert!(find("general", AgentTypeSource::User).problem.unwrap().contains("own name"));
        assert_eq!(all(&places, &t).len(), 12 + 4, "a README is no type");

        let pending = find("deployer", AgentTypeSource::Project);
        assert_eq!(pending.state, AgentTypeState::Pending);
        let block = render(&all(&places, &t)).unwrap();
        assert!(block.contains("- builder: My builder") && !block.contains("deployer"), "{block}");
        assert!(pick(&all(&places, &t), "deployer", None).unwrap_err().contains("waits for the user's approval"));

        t.set(&project, "deployer.md", pending.fingerprint.as_deref().unwrap(), Some(true)).unwrap();
        assert_eq!(find("deployer", AgentTypeSource::Project).state, AgentTypeState::Active);
        assert!(render(&all(&places, &t)).unwrap().contains("- deployer: Ships 'b'it (reads only)"));
        write(&dir, "deployer.md", "---\ndescription: Ships it\n---\nShip everything.");
        assert_eq!(find("deployer", AgentTypeSource::Project).state, AgentTypeState::Pending, "another content is another question");
    }

    #[test]
    fn an_exact_name_wins_over_the_other_words_for_the_plain_kinds() {
        let mut types: Vec<AgentTypeView> = built_in().collect();
        let (kind, t) = pick(&types, "researcher", Some(AgentKind::Explore)).unwrap();
        assert_eq!((kind, t.unwrap().name), (AgentKind::Explore, "researcher".to_owned()));
        assert_eq!(pick(&types, "coder", Some(AgentKind::General)).unwrap(), (AgentKind::General, None));
        let mut own = types[2].clone();
        own.agent_type.name = "coder".into();
        own.source = AgentTypeSource::User;
        types.push(own);
        assert_eq!(pick(&types, "coder", Some(AgentKind::General)).unwrap().1.unwrap().name, "coder");
        let err = pick(&types, "wizard", None).unwrap_err();
        assert!(err.contains("no agent type `wizard`") && err.contains("general, explore, builder") && err.contains("coder"), "{err}");
    }

    #[test]
    fn many_types_are_named_but_not_all_described() {
        let types: Vec<AgentTypeView> = (0..25)
            .map(|i| {
                let mut v = built_in().next().unwrap();
                v.source = AgentTypeSource::User;
                v.agent_type.name = format!("t{i}");
                v
            })
            .collect();
        let block = render(&types).unwrap();
        assert!(block.contains("- t19: ") && !block.contains("- t20: ") && block.contains("Also: t20, t21"), "{block}");
    }
}
