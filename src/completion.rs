use anyhow::{Result, bail, ensure};
use futures::StreamExt;
use rig_core::{
    DynModel,
    completion::{CompletionRequest, CompletionResponse},
    operation::Completion,
    streaming::{Item, PartKind, StreamEvent},
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) type ChatModel = DynModel<Completion>;

const MAX_REPLY: usize = 2 * 1024 * 1024;

/// Preserve the text already shown if the provider disconnects or the user stops.
pub(crate) async fn stream(
    model: &ChatModel,
    request: CompletionRequest,
    cancel: &CancellationToken,
    text: &mut String,
    mut on_delta: impl FnMut(&str) + Send,
) -> Result<CompletionResponse> {
    let mut response = model.stream(request)?;
    let mut cursor = text.len();
    let mut reasoning = 0;
    let mut calls = 0;
    let mut timer = tokio::time::interval(Duration::from_millis(16));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut flush = |text: &str| {
        if cursor < text.len() {
            on_delta(&text[cursor..]);
            cursor = text.len();
        }
    };
    let result = async {
        loop {
            let next = tokio::select! { biased;
                _ = cancel.cancelled() => bail!("Stopped"),
                _ = timer.tick() => { flush(text); continue; },
                next = response.next() => next,
            };
            let Some(item) = next else {
                return Ok(response.finish().await?);
            };
            match item? {
                Item::Event(StreamEvent::Text { text: delta, .. }) => {
                    ensure!(
                        text.len() + delta.len() <= MAX_REPLY,
                        "The response exceeded the size limit"
                    );
                    text.push_str(&delta);
                }
                Item::Event(StreamEvent::Reasoning { text: delta, .. }) => {
                    reasoning += delta.len();
                    ensure!(
                        reasoning <= MAX_REPLY,
                        "The reasoning exceeded the size limit"
                    );
                }
                Item::Event(StreamEvent::Start {
                    kind: PartKind::ToolCall,
                    ..
                }) => {
                    calls += 1;
                    ensure!(calls <= 32, "Too many tool calls in one reply");
                }
                _ => {}
            }
        }
    }
    .await;
    flush(text);
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rig_core::providers::ollama::OllamaConfig;
    use rig_reqwest::{ReqwestClient, reqwest};
    use serde_json::Value;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        task::JoinHandle,
    };

    pub(crate) async fn ollama_fixture(
        responses: Vec<String>,
    ) -> Result<(ChatModel, JoinHandle<Result<Vec<Value>>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;
        let model = OllamaConfig::new()
            .with_base_url(format!("http://{}", listener.local_addr()?))
            .connect(ReqwestClient::from(http))
            .native_completion("local-model")
            .erase();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (socket, _) = listener.accept().await?;
                let mut reader = BufReader::new(socket);
                let mut line = String::new();
                reader.read_line(&mut line).await?;
                ensure!(
                    line.starts_with("POST /api/chat "),
                    "Unexpected endpoint: {line}"
                );
                let mut length = None;
                loop {
                    line.clear();
                    ensure!(
                        reader.read_line(&mut line).await? > 0,
                        "Missing HTTP headers"
                    );
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = Some(value.trim().parse()?);
                    }
                }
                let mut body =
                    vec![0; length.ok_or_else(|| anyhow::anyhow!("Missing request body"))?];
                reader.read_exact(&mut body).await?;
                requests.push(serde_json::from_slice(&body)?);
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.len()
                );
                reader.get_mut().write_all(headers.as_bytes()).await?;
                reader.get_mut().write_all(response.as_bytes()).await?;
            }
            Ok(requests)
        });
        Ok((model, server))
    }

    #[tokio::test]
    async fn incomplete_provider_reply_keeps_visible_text_and_fails() -> Result<()> {
        let (model, server) = ollama_fixture(vec![
            "{\"message\":{\"content\":\"日本\",\"thinking\":\"private\"},\"done\":false}\n".into(),
        ])
        .await?;
        let mut text = String::new();
        let mut visible = String::new();
        let result = stream(
            &model,
            CompletionRequest::new("Hi"),
            &CancellationToken::new(),
            &mut text,
            |delta| visible.push_str(delta),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(text, "日本");
        assert_eq!(visible, text);
        server.await??;
        Ok(())
    }
}
