use markdown::{ParseOptions, mdast::Node, to_mdast};

pub(crate) fn speech_segments(markdown: &str) -> Vec<String> {
    let Ok(tree) = to_mdast(markdown, &ParseOptions::gfm()) else {
        return Vec::new();
    };
    let mut visible = String::new();
    prose(&tree, &mut visible);

    const MAX_SEGMENT: usize = 480;
    let mut spoken = Vec::new();
    let mut sentence = String::new();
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
    spoken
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
    use super::speech_segments;

    #[test]
    fn four_space_fence_marker_does_not_close_code() {
        let markdown = "Before.\n\n```rust\nprivate();\n    ```\nStill private.\n```\n\nAfter.";
        assert_eq!(speech_segments(markdown), ["Before.", "After."]);
    }

    #[test]
    fn hides_nested_and_unterminated_fences() {
        let markdown =
            "> - Before.\n>\n>   ```text\n>   Private.\n>   ```\n\nAfter.\n\n~~~sh\nSecret.";
        assert_eq!(speech_segments(markdown), ["Before.", "After."]);
    }

    #[test]
    fn hides_multiline_html_and_accepts_mixed_case_closing_tags() {
        let markdown = "<sTyLe>\n```\n</StYlE>\n\n<!--\n\nNot visible.\n-->\n\nVisible.";
        assert_eq!(speech_segments(markdown), ["Visible."]);
    }

    #[test]
    fn speaks_rich_text_without_links_or_image_payloads() {
        let markdown = "# Hello!\n\nWelcome to [**our home**][home], `private()` friend.\n\n\
                        ![private alt](https://example.com/image) ![private ref][image]\n\n\
                        <https://example.com/autolink> https://example.com/bare\n\n\
                        [home]: https://example.com/private \"Private title\"\n\
                        [image]: https://example.com/other-image";
        assert_eq!(
            speech_segments(markdown),
            ["Hello!", "Welcome to our home, friend."]
        );
    }

    #[test]
    fn segments_long_multibyte_words_without_losing_text() {
        let word = format!("x{}", "界".repeat(321));
        let markdown = format!("{word}. Done!");
        let segments = speech_segments(&markdown);
        assert_eq!(
            segments.iter().map(String::len).collect::<Vec<_>>(),
            [478, 480, 7, 5]
        );
        assert_eq!(segments[..3].concat(), format!("{word}."));
        assert_eq!(segments[3], "Done!");
    }
}
