use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::approval::ToolPreview;
use crate::error::HarnessError;
use crate::tasks::BackgroundTaskQueue;
use crate::traits::Tool;
use crate::types::ToolResult;

pub struct ProcessTool {
    queue: Arc<BackgroundTaskQueue>,
}

impl ProcessTool {
    pub fn new(queue: Arc<BackgroundTaskQueue>) -> Self {
        Self { queue }
    }
}

#[async_trait]
impl Tool for ProcessTool {
    fn name(&self) -> &str {
        "process"
    }

    fn description(&self) -> &str {
        "Manage background tasks: 'list' running and recent jobs, 'poll' status and output tail, 'log' to read a job's full output log, 'wait' for a job (or any running job) to finish without busy-polling, 'send_input' to write to a running job's stdin, or 'kill' a running process."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "poll", "log", "wait", "send_input", "kill"],
                    "description": "The action to perform: 'list', 'poll', 'log', 'wait', 'send_input', or 'kill'"
                },
                "job_id": {
                    "type": "string",
                    "description": "Target job ID (required for 'poll', 'log', 'send_input', and 'kill'; optional for 'wait' to wait for any running job)"
                },
                "timeout_s": {
                    "type": "integer",
                    "description": "Max seconds to wait for 'wait' action before returning current status; omitted or 0 waits without a deadline until the job finishes (explicit positive values cap at 3600)"
                },
                "input": {
                    "type": "string",
                    "description": "Text to write to the job's stdin (required for 'send_input'; include '\\n' if a newline is needed)"
                },
                "tail": {
                    "type": "integer",
                    "description": "Number of log lines to read from the tail when polling or waiting (default 40)"
                }
            },
            "required": ["action"]
        })
    }

    fn is_mutating(&self) -> bool {
        true
    }

    fn is_mutating_call(&self, args: &serde_json::Value) -> bool {
        let action = args.get("action").and_then(|a| a.as_str()).unwrap_or("");
        action == "kill" || action == "send_input"
    }

    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        let action = args.get("action").and_then(|a| a.as_str())?;
        if action == "kill" {
            let job_id = args.get("job_id").and_then(|j| j.as_str())?;
            Some(ToolPreview {
                target: Some(format!("kill background task {job_id}")),
                diff: None,
            })
        } else if action == "send_input" {
            let job_id = args.get("job_id").and_then(|j| j.as_str())?;
            Some(ToolPreview {
                target: Some(format!("send_input to background task {job_id}")),
                diff: None,
            })
        } else {
            None
        }
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let action = match args.get("action").and_then(|a| a.as_str()) {
            Some(a) => a,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'action'",
                ))
            }
        };

        match action {
            "list" => {
                let jobs = self.queue.list();
                if jobs.is_empty() {
                    return Ok(ToolResult::success(call_id, "No background tasks."));
                }
                let out = serde_json::to_string_pretty(&jobs).unwrap_or_default();
                Ok(ToolResult::success(call_id, out))
            }
            "poll" => {
                let job_id = match args.get("job_id").and_then(|j| j.as_str()) {
                    Some(j) => j,
                    None => {
                        return Ok(ToolResult::error(
                            call_id,
                            "Missing argument 'job_id' for poll action",
                        ))
                    }
                };
                let tail = args.get("tail").and_then(|t| t.as_u64()).unwrap_or(40) as usize;
                match self.queue.poll(job_id, tail) {
                    Ok(res) => {
                        // Exactly-once delivery: a repeat poll of a finished job
                        // returns a pointer instead of the tail again, so the
                        // same output never enters the context twice.
                        let out = if res.already_delivered {
                            let mut v =
                                serde_json::to_value(&res).unwrap_or(serde_json::Value::Null);
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert(
                                    "note".to_string(),
                                    serde_json::Value::String(format!(
                                        "Output already delivered once (earlier poll/wait or the job-completion notice in this conversation); not repeated here to save context. Read the full log with process(action='log', job_id='{}') or read_file on {}",
                                        res.id, res.log_path
                                    )),
                                );
                            }
                            serde_json::to_string_pretty(&v).unwrap_or_default()
                        } else {
                            serde_json::to_string_pretty(&res).unwrap_or_default()
                        };
                        Ok(ToolResult::success(call_id, out))
                    }
                    Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
                }
            }
            "log" => {
                let job_id = match args.get("job_id").and_then(|j| j.as_str()) {
                    Some(j) => j,
                    None => {
                        return Ok(ToolResult::error(
                            call_id,
                            "Missing argument 'job_id' for log action",
                        ))
                    }
                };
                match self.queue.read_log(job_id) {
                    Ok(res) => {
                        let out = serde_json::to_string_pretty(&res).unwrap_or_default();
                        Ok(ToolResult::success(call_id, out))
                    }
                    Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
                }
            }
            "wait" => {
                let job_id = args.get("job_id").and_then(|j| j.as_str());
                let timeout = args
                    .get("timeout_s")
                    .and_then(|t| t.as_u64())
                    .filter(|&t| t > 0)
                    .map(|t| std::time::Duration::from_secs(t.min(3600)));
                let tail = args.get("tail").and_then(|t| t.as_u64()).unwrap_or(40) as usize;
                match self.queue.wait(job_id, timeout, tail, cancel_token).await {
                    Ok(res) => {
                        let out = serde_json::to_string_pretty(&res).unwrap_or_default();
                        Ok(ToolResult::success(call_id, out))
                    }
                    Err(HarnessError::Cancelled) => {
                        Ok(ToolResult::error(call_id, "Wait cancelled"))
                    }
                    Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
                }
            }
            "send_input" => {
                let job_id = match args.get("job_id").and_then(|j| j.as_str()) {
                    Some(j) => j,
                    None => {
                        return Ok(ToolResult::error(
                            call_id,
                            "Missing argument 'job_id' for send_input action",
                        ))
                    }
                };
                let input = match args.get("input").and_then(|i| i.as_str()) {
                    Some(i) => i,
                    None => {
                        return Ok(ToolResult::error(
                            call_id,
                            "Missing argument 'input' for send_input action",
                        ))
                    }
                };
                match self.queue.send_input(job_id, input) {
                    Ok(()) => Ok(ToolResult::success(
                        call_id,
                        format!(
                            "Sent input ({} bytes) to process '{}'.",
                            input.len(),
                            job_id
                        ),
                    )),
                    Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
                }
            }
            "kill" => {
                let job_id = match args.get("job_id").and_then(|j| j.as_str()) {
                    Some(j) => j,
                    None => {
                        return Ok(ToolResult::error(
                            call_id,
                            "Missing argument 'job_id' for kill action",
                        ))
                    }
                };
                match self.queue.kill(job_id) {
                    Ok(true) => Ok(ToolResult::success(
                        call_id,
                        format!("Process '{}' killed.", job_id),
                    )),
                    Ok(false) => Ok(ToolResult::error(
                        call_id,
                        format!("Process '{}' not found or already stopped.", job_id),
                    )),
                    Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
                }
            }
            other => Ok(ToolResult::error(
                call_id,
                format!(
                    "Unknown action '{}'. Valid actions: list, poll, log, wait, send_input, kill",
                    other
                ),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_process_tool_mutation_and_preview() {
        let temp = tempfile::tempdir().unwrap();
        let queue = Arc::new(BackgroundTaskQueue::new(temp.path().to_path_buf()));
        let tool = ProcessTool::new(queue);

        assert!(tool.is_mutating());
        assert!(!tool.is_mutating_call(&json!({"action": "list"})));
        assert!(!tool.is_mutating_call(&json!({"action": "poll", "job_id": "job_123"})));
        assert!(tool.is_mutating_call(&json!({"action": "kill", "job_id": "job_123"})));

        let preview = tool
            .preview(&json!({"action": "kill", "job_id": "job_123"}))
            .await;
        assert!(preview.is_some());
        assert_eq!(
            preview.unwrap().target,
            Some("kill background task job_123".to_string())
        );

        let preview_list = tool.preview(&json!({"action": "list"})).await;
        assert!(preview_list.is_none());

        assert!(!tool.is_mutating_call(&json!({"action": "wait"})));
        assert!(tool.is_mutating_call(&json!({"action": "send_input", "job_id": "job_123"})));
    }

    #[tokio::test]
    async fn test_process_tool_wait_and_send_input() {
        let temp = tempfile::tempdir().unwrap();
        let queue = Arc::new(BackgroundTaskQueue::new(temp.path().to_path_buf()));
        let tool = ProcessTool::new(queue.clone());
        let cancel = CancellationToken::new();

        // Spawn a command that reads one line from stdin and echoes it back.
        #[cfg(unix)]
        let cmd = "read line; echo got:$line";
        #[cfg(windows)]
        let cmd = "set /p line= && call echo got:%line%";
        let job_id = queue.spawn(cmd, temp.path()).unwrap();

        let send_res = tool
            .execute(
                "c1",
                &json!({"action": "send_input", "job_id": job_id, "input": "hello\n"}),
                &cancel,
            )
            .await
            .unwrap();
        assert!(!send_res.is_error, "{:?}", send_res);

        let wait_res = tool
            .execute(
                "c2",
                &json!({"action": "wait", "job_id": job_id, "timeout_s": 5}),
                &cancel,
            )
            .await
            .unwrap();
        assert!(!wait_res.is_error, "{:?}", wait_res);
        let parsed: serde_json::Value = serde_json::from_str(&wait_res.content).unwrap();
        assert_eq!(parsed["completed"], true);
        assert_eq!(parsed["timed_out"], false);
        assert!(
            parsed["job"]["output_tail"]
                .as_str()
                .unwrap_or("")
                .contains("got:hello"),
            "unexpected output_tail: {:?}",
            parsed
        );
    }

    #[tokio::test]
    async fn test_process_tool_log_serves_full_output() {
        let temp = tempfile::tempdir().unwrap();
        let queue = Arc::new(BackgroundTaskQueue::new(temp.path().join("jobs")));
        let tool = ProcessTool::new(queue.clone());
        let cancel = CancellationToken::new();

        let job_id = queue.spawn("echo luna-full-log-line", temp.path()).unwrap();
        let wait_res = tool
            .execute(
                "w",
                &json!({"action": "wait", "job_id": job_id, "timeout_s": 10}),
                &cancel,
            )
            .await
            .unwrap();
        assert!(!wait_res.is_error, "{:?}", wait_res);

        assert!(!tool.is_mutating_call(&json!({"action": "log", "job_id": job_id})));

        let log_res = tool
            .execute("l", &json!({"action": "log", "job_id": job_id}), &cancel)
            .await
            .unwrap();
        assert!(!log_res.is_error, "{:?}", log_res);
        let parsed: serde_json::Value = serde_json::from_str(&log_res.content).unwrap();
        assert!(
            parsed["content"]
                .as_str()
                .unwrap_or("")
                .contains("luna-full-log-line"),
            "unexpected log content: {:?}",
            parsed
        );
        assert_eq!(parsed["truncated"], false);
    }
}
