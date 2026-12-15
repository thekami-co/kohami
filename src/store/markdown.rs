use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};

pub fn export(c: &mut Connection, page: i64, path: &Path) -> Result<()> {
    export_markdown(c, page, path)
        .with_context(|| format!("Could not export chat to {}", path.display()))
}

fn export_markdown(c: &mut Connection, page: i64, path: &Path) -> Result<()> {
    let tx = c.transaction()?;
    let (title, name): (String, String) = tx
        .query_row(
            "SELECT p.title, s.name FROM pages p CROSS JOIN settings s WHERE p.id=?1 AND s.id=1",
            [page],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("This chat no longer exists")?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut document = tempfile::NamedTempFile::new_in(parent)?;
    let mut attachments = None;
    {
        let mut output = BufWriter::new(document.as_file_mut());
        write!(output, "# ")?;
        markdown_label(&mut output, &title)?;
        writeln!(output, "\n")?;
        let mut messages = tx.prepare_cached(
            "SELECT id, role, content, status FROM messages WHERE page_id=?1 ORDER BY id",
        )?;
        let mut images =
            tx.prepare_cached("SELECT png FROM images WHERE message_id=?1 ORDER BY id")?;
        let mut messages = messages.query([page])?;
        while let Some(message) = messages.next()? {
            let id: i64 = message.get(0)?;
            let role = message.get_ref(1)?.as_str()?;
            let content = message.get_ref(2)?.as_str()?;
            let status = message.get_ref(3)?.as_str()?;
            write!(output, "## ")?;
            markdown_label(&mut output, if role == "user" { "You" } else { &name })?;
            match status {
                "pending" | "interrupted" => write!(output, " (Interrupted)")?,
                "failed" => write!(output, " (Failed)")?,
                _ => {}
            }
            writeln!(output, "\n\n{content}")?;
            if let Some((marker, count)) = unclosed_fence(content) {
                for _ in 0..count {
                    output.write_all(&[marker])?;
                }
                writeln!(output)?;
            }
            writeln!(output)?;
            let mut images = images.query([id])?;
            let mut index = 0;
            while let Some(row) = images.next()? {
                let folder = match &mut attachments {
                    Some(folder) => folder,
                    None => attachments.insert(
                        tempfile::Builder::new()
                            .prefix("kohami-attachments-")
                            .tempdir_in(parent)?,
                    ),
                }
                .path();
                let relative = folder
                    .file_name()
                    .and_then(|name| name.to_str())
                    .context("Invalid attachment folder name")?;
                index += 1;
                let filename = format!("{id}-{index}.png");
                fs::write(folder.join(&filename), row.get_ref(0)?.as_blob()?)?;
                writeln!(output, "![Attachment {index}]({relative}/{filename})\n")?;
            }
        }
        output.flush()?;
    }
    tx.commit()?;
    document.persist(path)?;
    if let Some(attachments) = attachments {
        let _ = attachments.keep();
    }
    Ok(())
}

fn unclosed_fence(content: &str) -> Option<(u8, usize)> {
    let mut open = None;
    for line in content.lines() {
        let fence = line.trim_start_matches(' ');
        if line.len() - fence.len() > 3 {
            continue;
        }
        let Some(&marker) = fence.as_bytes().first() else {
            continue;
        };
        if !matches!(marker, b'`' | b'~') {
            continue;
        }
        let count = fence.bytes().take_while(|&byte| byte == marker).count();
        if count < 3 {
            continue;
        }
        let tail = &fence[count..];
        match open {
            Some((opened, minimum))
                if marker == opened && count >= minimum && tail.trim().is_empty() =>
            {
                open = None;
            }
            None if marker == b'~' || !tail.contains('`') => open = Some((marker, count)),
            _ => {}
        }
    }
    open
}

fn markdown_label(out: &mut impl Write, label: &str) -> std::io::Result<()> {
    for ch in label.chars() {
        if ch.is_ascii_punctuation() {
            out.write_all(b"\\")?;
        }
        if ch.is_control() {
            out.write_all(b" ")?;
        } else {
            write!(out, "{ch}")?;
        }
    }
    Ok(())
}
