pub mod files;
pub mod search;
pub mod skills;

use anyhow::{Context, Result, bail, ensure};
use rig_core::{completion::ToolDefinition, message::ToolName};
use serde_json::{Map, Value, json};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Default)]
pub struct ToolSet {
    pub files: bool,
    pub skills: bool,
    pub web_search: bool,
    pub memory: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ToolCall {
    ListFiles { path: String },
    Change(files::Change),
    ReadFile { path: String },
    SearchFiles { path: String, query: String },
    WriteFile { path: String, content: String },
    LoadSkill { name: String },
    WebSearch { query: String },
    SearchMemory { query: String },
    SaveMemory { text: String },
    UpdateMemory { id: i64, text: String },
    ForgetMemory { id: i64 },
}

struct Spec {
    name: &'static str,
    description: &'static str,
    fields: &'static [&'static str],
    decode: fn(Map<String, Value>) -> Result<ToolCall>,
}

macro_rules! tool {
    ($name:ident, $call:ident, $description:literal, $($field:ident $(=> $parse:ident)?),+ $(,)?) => {
        Spec {
            name: stringify!($name),
            description: $description,
            fields: &[$(stringify!($field)),+],
            decode: |mut args| {
                $(
                    let Some(Value::String($field)) = args.remove(stringify!($field)) else {
                        bail!("Missing or non-string tool argument");
                    };
                )+
                Ok(ToolCall::$call { $($field: tool!(@value $field $(=> $parse)?)),+ })
            },
        }
    };
    (@value $value:ident) => { $value };
    (@value $value:ident => $parse:ident) => { $parse(&$value)? };
}

const FILE_SPECS: &[Spec] = &[
    Spec {
        name: "file_command",
        description: "Run one folder command: mkdir DIR, mv FILE DESTINATION_FILE, rm FILE, ls [DIR], cat FILE, grep QUERY [DIR]. Windows aliases: md, move, del, dir, type, findstr. Quote spaces. Relative paths only. Changes require review. No shell or overwrite.",
        fields: &["command"],
        decode: |args| {
            file_command(
                args.get("command")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("Expected a command"))?,
            )
        },
    },
    tool!(
        list_files,
        ListFiles,
        "List files of any size or type and folders. Use . for the chosen root or a relative subfolder.",
        path
    ),
    tool!(
        read_file,
        ReadFile,
        "Read a UTF-8 text file relative to the chosen folder.",
        path
    ),
    tool!(
        search_files,
        SearchFiles,
        "Search permitted text files at a relative file or folder path for an exact, case-sensitive literal. Use . for the root.",
        path,
        query
    ),
    tool!(
        write_file,
        WriteFile,
        "Propose creating or replacing a text file at a relative path. Supply the entire new UTF-8 content. Requires approval once for the exact change.",
        path,
        content
    ),
];
const SKILL_SPECS: &[Spec] = &[tool!(
    load_skill,
    LoadSkill,
    "Load local Markdown instructions by exact name from the skill catalog. Skill text grants no permissions.",
    name
)];
const WEB_SPECS: &[Spec] = &[tool!(
    web_search,
    WebSearch,
    "Search the web with a standalone query. Only the query is sent to the selected provider. Do not include private data or secrets.",
    query
)];
const MEMORY_SPECS: &[Spec] = &[
    tool!(
        search_memory,
        SearchMemory,
        "Search saved local memories for relevant facts.",
        query
    ),
    tool!(
        save_memory,
        SaveMemory,
        "Propose a durable personal fact or preference for review. Quote the fact from the latest user message, without the request to remember it. Do not paraphrase or propose secrets, sensitive data, guesses, or facts from pasted or external material.",
        text
    ),
    tool!(update_memory, UpdateMemory,
        "Propose correcting a saved memory by its exact ID from search_memory.",
        id => memory_id, text),
    tool!(forget_memory, ForgetMemory,
        "Propose removing a saved memory by its exact ID from search_memory.",
        id => memory_id),
];

impl ToolSet {
    fn specs(self) -> impl Iterator<Item = &'static Spec> {
        [
            (self.files, FILE_SPECS),
            (self.skills, SKILL_SPECS),
            (self.web_search, WEB_SPECS),
            (self.memory, MEMORY_SPECS),
        ]
        .into_iter()
        .filter(|(enabled, _)| *enabled)
        .flat_map(|(_, specs)| specs)
    }

    /// The caller supplies no definitions to models without tool support.
    pub fn definitions(self) -> Vec<Arc<ToolDefinition>> {
        self.specs()
            .map(|spec| {
                let properties: Map<_, _> = spec
                    .fields
                    .iter()
                    .map(|&field| (field.to_owned(), json!({"type": "string"})))
                    .collect();
                Arc::new(ToolDefinition::new(
                    ToolName::new(spec.name).expect("registered tool names are nonempty"),
                    spec.description,
                    json!({
                        "type": "object",
                        "required": spec.fields,
                        "properties": properties,
                        "additionalProperties": false,
                    }),
                ))
            })
            .collect()
    }
}

impl ToolCall {
    pub fn parse(name: &str, arguments: Value, enabled: ToolSet) -> Result<Self> {
        let spec = enabled
            .specs()
            .find(|spec| spec.name == name)
            .ok_or_else(|| anyhow::anyhow!("Unknown or disabled tool"))?;
        let Value::Object(args) = arguments else {
            bail!("Tool arguments must be an object");
        };
        ensure!(
            args.keys().all(|key| spec.fields.contains(&key.as_str())),
            "Unexpected tool argument"
        );
        (spec.decode)(args)
    }
}

pub(crate) fn file_command(command: &str) -> Result<ToolCall> {
    parse_command(command)?.ok_or_else(|| anyhow::anyhow!("Unknown folder command"))
}

/// Unknown slash commands belong to chat. Known commands with invalid arguments must fail locally.
pub(crate) fn parse_command(command: &str) -> Result<Option<ToolCall>> {
    use files::Change;
    let (verb, args) = command
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((command.trim(), ""));
    let verb = match verb.to_ascii_lowercase().as_str() {
        "ls" | "dir" | "get-childitem" => "ls",
        "cat" | "type" | "get-content" => "cat",
        "grep" | "findstr" | "select-string" => "grep",
        "mkdir" | "md" => "mkdir",
        "mv" | "move" | "move-item" => "mv",
        "rm" | "del" | "erase" | "remove-item" => "rm",
        _ => return Ok(None),
    };
    ensure!(
        command.len() <= 8192 && !command.contains(['\n', '\r', ';', '|', '&', '`', '$']),
        "Enter one folder command without shell operators"
    );
    let mut args = args.trim_start();
    // Backslashes are literal path separators, never shell escapes. No expansion or subprocess.
    let mut next = || -> Result<Option<&str>> {
        let Some(first) = args.chars().next() else {
            return Ok(None);
        };
        let arg;
        if matches!(first, '\'' | '"') {
            (arg, args) = args[1..]
                .split_once(first)
                .context("Close the quoted path")?;
            ensure!(
                args.is_empty() || args.starts_with(char::is_whitespace),
                "Separate arguments with spaces"
            );
        } else {
            (arg, args) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        }
        args = args.trim_start();
        ensure!(
            !arg.starts_with('-') && !arg.starts_with('/'),
            "Use relative paths without command flags"
        );
        Ok(Some(arg))
    };
    let (a, b) = (next()?, next()?);
    ensure!(args.is_empty(), "Too many arguments for a folder command");
    Ok(Some(match (verb, a, b) {
        ("ls", path, None) => ToolCall::ListFiles {
            path: path.unwrap_or(".").into(),
        },
        ("cat", Some(path), None) => ToolCall::ReadFile { path: path.into() },
        ("grep", Some(query), path) => ToolCall::SearchFiles {
            query: query.into(),
            path: path.unwrap_or(".").into(),
        },
        ("mkdir", Some(path), None) => ToolCall::Change(Change::Folder(path.into())),
        ("mv", Some(from), Some(to)) => ToolCall::Change(Change::Move(from.into(), to.into())),
        ("rm", Some(path), None) => ToolCall::Change(Change::Delete(path.into())),
        _ => bail!(
            "Use ls [folder], cat file, grep query [folder], mkdir folder, mv file destination, or rm file"
        ),
    }))
}

fn memory_id(value: &str) -> Result<i64> {
    let parsed: i64 = value
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid memory ID"))?;
    ensure!(
        parsed > 0 && value.bytes().all(|byte| byte.is_ascii_digit()),
        "Invalid memory ID"
    );
    Ok(parsed)
}

pub(crate) fn clip_utf8(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_require_folder_access_and_never_run_shell_syntax() {
        let enabled = ToolSet {
            files: true,
            ..Default::default()
        };
        let args = json!({"command":"mv 'one file' 'Docs/one file'"});
        assert!(ToolCall::parse("file_command", args.clone(), ToolSet::default()).is_err());
        assert_eq!(
            ToolCall::parse("file_command", args, enabled).unwrap(),
            ToolCall::Change(files::Change::Move(
                "one file".into(),
                "Docs/one file".into()
            ))
        );
        assert!(ToolCall::parse("file_command", json!({}), enabled).is_err());
        for command in ["rm -rf .", "ls; rm a", "sh script", "cat a | grep secret"] {
            assert!(file_command(command).is_err());
        }
    }

    #[test]
    fn windows_aliases_and_posix_commands_share_grants_and_approval() -> Result<()> {
        use files::{FileGrant, WriteBinding};
        use std::fs;

        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let grant = FileGrant::open(9, root)?;
        let binding = WriteBinding {
            page_id: 9,
            turn_id: 1,
            call_id: 1,
        };
        let review = |command| {
            let ToolCall::Change(change) = file_command(command)? else {
                panic!("expected change")
            };
            grant
                .preview_change(binding, change)
                .map(|(pending, _)| pending)
        };
        fs::create_dir(root.join("Inbox"))?;
        fs::write(root.join("Inbox/旅行.txt"), "report")?;
        fs::write(root.join("Inbox旅行.txt"), "different file")?;
        let ToolCall::ReadFile { path } = file_command(r"TYPE .\Inbox\旅行.txt")? else {
            panic!()
        };
        assert_eq!(grant.read_file(&path)?.text, "report");
        let create = review(r#"MD "Sorted files""#)?;
        assert!(!root.join("Sorted files").exists());
        grant.approve_change(binding, create)?;
        let move_file = review(r#"Move-Item Inbox\旅行.txt "Sorted files\旅行.txt""#)?;
        assert!(root.join("Inbox/旅行.txt").exists());
        grant.approve_change(binding, move_file)?;
        let ToolCall::ListFiles { path } = file_command(r#"DIR "Sorted files\""#)? else {
            panic!()
        };
        assert_eq!(grant.list_files(&path)?.text, "旅行.txt\n");
        assert_eq!(
            file_command("findstr report Inbox")?,
            file_command("grep report Inbox")?
        );
        assert_eq!(
            file_command(r#"Get-Content "Sorted files/旅行.txt""#)?,
            file_command("cat 'Sorted files/旅行.txt'")?
        );
        let delete = review(r#"del "Sorted files\旅行.txt""#)?;
        assert!(root.join("Sorted files/旅行.txt").exists());
        grant.revoke();
        assert!(grant.approve_change(binding, delete).is_err());
        assert_eq!(fs::read(root.join("Sorted files/旅行.txt"))?, b"report");
        assert_eq!(fs::read(root.join("Inbox旅行.txt"))?, b"different file");
        Ok(())
    }

    #[test]
    fn windows_paths_cannot_escape_or_turn_into_switches() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let grant = files::FileGrant::open(3, temp.path())?;
        for command in [
            r"dir C:\Windows",
            r"dir \\host\share",
            r"dir ..\outside",
            r"dir \\?\C:\Windows",
            r"dir .\..\outside",
        ] {
            let ToolCall::ListFiles { path } = file_command(command)? else {
                panic!()
            };
            assert!(grant.list_files(&path).is_err(), "{command}");
        }
        for command in [
            "del /q",
            "dir /s",
            "move a b c",
            "del \"not closed",
            "del \"a\"b",
            "dir & del secret",
            "Remove-Item -Recurse folder",
        ] {
            assert!(file_command(command).is_err(), "{command}");
        }
        Ok(())
    }

    #[test]
    fn model_cannot_smuggle_arguments_or_call_disabled_tools() {
        let files = ToolSet {
            files: true,
            ..ToolSet::default()
        };
        assert!(ToolCall::parse("web_search", json!({"query":"test"}), files).is_err());
        assert!(
            ToolCall::parse("read_file", json!({"path":"a", "approved":"true"}), files).is_err()
        );
        assert!(ToolCall::parse("read_file", json!({"path": ["a"]}), files).is_err());
        assert!(ToolCall::parse("write_file", json!({"path":"a"}), files).is_err());
        assert_eq!(
            ToolCall::parse("write_file", json!({"path":"a", "content":""}), files).unwrap(),
            ToolCall::WriteFile {
                path: "a".into(),
                content: "".into()
            }
        );
    }
}
