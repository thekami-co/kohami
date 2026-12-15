use markdown::{ParseOptions, mdast::Node, to_mdast};

#[derive(Default)]
pub struct SpeechText {
    block: String,
    line: String,
    continued: bool,
    hidden: Option<HiddenBlock>,
}

#[derive(Clone, Copy)]
enum HiddenBlock {
    Fence(Fence),
    Html(&'static str),
}

#[derive(Clone, Copy)]
struct Fence {
    marker: char,
    width: usize,
}

impl SpeechText {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, delta: &str) -> Vec<String> {
        let mut spoken = Vec::new();
        for line in delta.split_inclusive('\n') {
            self.line.push_str(line);
            if line.ends_with('\n') {
                self.complete_line(&mut spoken);
            }
        }
        // A plain paragraph has a stable prefix at a complete sentence. Rich or
        // ambiguous Markdown waits for a complete block, so links/code are not spoken.
        if self.hidden.is_none()
            && self.block.is_empty()
            && let Some(end) = plain_sentence(&self.line)
        {
            speak_block(&self.line[..end], &mut spoken);
            self.line.drain(..end);
            self.continued = true;
        }
        spoken
    }

    pub fn finish(&mut self) -> Vec<String> {
        let mut spoken = Vec::new();
        if !self.line.is_empty() {
            self.complete_line(&mut spoken);
        }
        self.flush(&mut spoken);
        self.hidden = None;
        spoken
    }

    fn complete_line(&mut self, spoken: &mut Vec<String>) {
        if let Some(hidden) = self.hidden {
            let closed = match hidden {
                HiddenBlock::Fence(fence) => {
                    fence_at(&self.line, false).is_some_and(|(found, rest)| {
                        found.marker == fence.marker
                            && found.width >= fence.width
                            && rest.trim().is_empty()
                    })
                }
                HiddenBlock::Html(end) => html_closed(&self.line, end),
            };
            if closed {
                self.hidden = None;
            }
        } else if !self.continued
            && let Some((fence, _)) = fence_at(&self.line, true)
        {
            self.flush(spoken);
            self.hidden = Some(HiddenBlock::Fence(fence));
        } else if !self.continued
            && let Some(end) = html_block_end(&self.line)
        {
            self.flush(spoken);
            if !html_closed(&self.line, end) {
                self.hidden = Some(HiddenBlock::Html(end));
            }
        } else if self.line.trim().is_empty() {
            self.flush(spoken);
        } else if self.block.is_empty()
            && plain_sentence(&self.line).is_some_and(|end| self.line[end..].trim().is_empty())
        {
            speak_block(self.line.trim(), spoken);
        } else {
            self.block.push_str(&self.line);
        }
        self.line.clear();
        self.continued = false;
    }

    fn flush(&mut self, spoken: &mut Vec<String>) {
        speak_block(&self.block, spoken);
        self.block.clear();
    }
}

fn fence_at(mut line: &str, opening: bool) -> Option<(Fence, &str)> {
    // Follow quote markers and a list item opener before checking the fence.
    let allow_indented_close = !opening;
    loop {
        let tail = line.trim_start_matches(' ');
        if line.len() - tail.len() > 3 && !allow_indented_close {
            return None;
        }
        line = tail;
        if let Some(inner) = line.strip_prefix('>') {
            line = inner.strip_prefix(' ').unwrap_or(inner);
        } else if opening {
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            let list = if (1..=9).contains(&digits) {
                line[digits..].strip_prefix(['.', ')'])
            } else {
                line.strip_prefix(['*', '+', '-'])
            };
            if let Some(rest) = list.and_then(|part| part.strip_prefix(' ')) {
                line = rest;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    let marker = line.chars().next()?;
    if !matches!(marker, '~' | '`') {
        return None;
    }
    let width = line.bytes().take_while(|c| *c == marker as u8).count();
    let rest = &line[width..];
    if width < 3 || (opening && marker == '`' && rest.contains('`')) {
        return None;
    }
    Some((Fence { marker, width }, rest))
}

fn html_block_end(line: &str) -> Option<&'static str> {
    let line = line.trim_start();
    if !line.starts_with('<') {
        return None;
    }
    let line = line.to_ascii_lowercase();
    for (start, end) in [("<!--", "-->"), ("<![cdata[", "]]>"), ("<?", "?>")] {
        if line.starts_with(start) {
            return Some(end);
        }
    }
    for (start, end) in [
        ("<script", "</script>"),
        ("<style", "</style>"),
        ("<pre", "</pre>"),
        ("<textarea", "</textarea>"),
    ] {
        if line
            .strip_prefix(start)
            .is_some_and(|rest| rest.starts_with('>') || rest.starts_with(char::is_whitespace))
        {
            return Some(end);
        }
    }
    None
}

fn html_closed(line: &str, end: &str) -> bool {
    line.as_bytes()
        .windows(end.len())
        .any(|part| part.eq_ignore_ascii_case(end.as_bytes()))
}

fn plain_sentence(line: &str) -> Option<usize> {
    if line.starts_with("    ") || line.starts_with(['\t', '#', '>', '-', '+']) {
        return None;
    }
    let mut end = None;
    let mut previous = None;
    for (index, ch) in line.char_indices() {
        if matches!(
            ch,
            '[' | ']' | '`' | '*' | '_' | '\\' | '<' | '>' | '~' | '&' | '/' | '|'
        ) {
            break;
        }
        if ch.is_whitespace() && matches!(previous, Some('.' | '?' | '!')) && index > 1 {
            end = Some(index);
        }
        previous = Some(ch);
    }
    end
}

fn speak_block(markdown: &str, spoken: &mut Vec<String>) {
    if markdown.trim().is_empty() {
        return;
    }
    let Ok(tree) = to_mdast(markdown, &ParseOptions::gfm()) else {
        return;
    };
    let mut visible = String::new();
    prose(&tree, &mut visible);
    let mut sentence = String::new();
    const MAX_SEGMENT: usize = 480;
    for word in visible.split_whitespace() {
        if !sentence.is_empty() {
            sentence.push(' ');
        }
        sentence.push_str(word);
        while sentence.len() > MAX_SEGMENT {
            let boundary = sentence.floor_char_boundary(MAX_SEGMENT);
            let end = sentence[..boundary].rfind(' ').unwrap_or(boundary);
            spoken.push(sentence[..end].to_owned());
            let separator = usize::from(sentence.as_bytes()[end] == b' ');
            sentence.drain(..end + separator);
        }
        if word.ends_with(['.', '?', '!']) {
            spoken.push(std::mem::take(&mut sentence));
        }
    }
    if !sentence.is_empty() {
        spoken.push(sentence);
    }
}

fn prose(node: &Node, output: &mut String) {
    match node {
        Node::Text(part) => output.push_str(&part.value),
        Node::Break(_) | Node::ThematicBreak(_) => output.push(' '),
        Node::Code(_)
        | Node::InlineCode(_)
        | Node::Html(_)
        | Node::Definition(_)
        | Node::Image(_)
        | Node::ImageReference(_) => (),
        Node::Link(link)
            if link
                .children
                .iter()
                .all(|child| matches!(child, Node::Text(text) if text.value == link.url)) => {}
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    prose(child, output);
                }
            }
            if matches!(
                node,
                Node::Paragraph(_) | Node::Heading(_) | Node::TableCell(_)
            ) {
                output.push(' ');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_plain_sentences_once_and_waits_for_link_label() {
        let mut speech = SpeechText::new();
        assert!(speech.push("Hello").is_empty());
        assert_eq!(speech.push(". Welcome "), ["Hello."]);
        assert!(speech.push("[home](https://example.com/priv").is_empty());
        assert_eq!(speech.push("ate)!\n\n"), ["Welcome home!"]);
        assert!(speech.finish().is_empty());
    }

    #[test]
    fn split_and_unfinished_code_fences_never_become_audio() {
        let mut speech = SpeechText::new();
        for delta in [
            "``",
            "`rust\nprivate(",
            ");\n\n",
            "```\n",
            "~~~sh\n",
            "secret. ",
        ] {
            assert!(speech.push(delta).is_empty());
        }
        assert!(speech.finish().is_empty());
    }

    #[test]
    fn skips_fence_markers_in_html_and_html_markers_in_fences() {
        let mut speech = SpeechText::new();
        assert_eq!(
            speech.push("<style>\n```\n</StYlE>\n\n```html\n<!--\n```\n\nVisible. "),
            ["Visible."]
        );
        assert!(speech.finish().is_empty());
    }

    #[test]
    fn never_speaks_a_multiline_html_comment_after_blank_lines() {
        let mut speech = SpeechText::new();
        assert!(speech.push("<!--\n\nNot visible. ").is_empty());
        assert_eq!(speech.push("\n-->\n\nVisible. "), ["Visible."]);
        assert!(speech.finish().is_empty());
    }
}
