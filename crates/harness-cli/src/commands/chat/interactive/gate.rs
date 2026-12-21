//! The classic REPL side of the `auto` setup gate.
//!
//! When `auto` has no decision model (or no active priority instruction) the message is held and
//! a numbered prompt offers the same two ways out as the TUI popup. Cancelling puts the exact
//! text back in the input line.
//!
//! The prompt blocks on stdin keys like the approval prompt does: the REPL is line-oriented here,
//! so a plain "answer with a number" is the least surprising thing to show.

use colored::Colorize;

use super::super::ui::ChatUi;

/// What the user chose at the gate.
pub enum GateChoice {
    /// Open the `/connect` menu (add a provider key), keeping the message held.
    Connect,
    /// Open the approval-model picker, keeping the message held.
    PickModel,
    /// Add a priority instruction, keeping the message held.
    AddInstruction,
    /// Give the message back.
    Cancel,
}

/// Render the gate prompt and read one choice from stdin.
pub async fn prompt_gate(
    ui: &ChatUi,
    needs_model: bool,
    needs_instructions: bool,
    instructions_active: usize,
) -> GateChoice {
    let mut rows: Vec<(&str, GateChoice)> = Vec::new();
    if needs_model {
        rows.push(("Connect a provider (add an API key)", GateChoice::Connect));
        rows.push((
            "I already have a decision model — pick it",
            GateChoice::PickModel,
        ));
    }
    if needs_instructions {
        rows.push(("Add a priority instruction", GateChoice::AddInstruction));
    }
    rows.push(("Cancel — put my message back", GateChoice::Cancel));

    ui.emit_above(&format!(
        "{} {}",
        "auto".cyan().bold(),
        "needs a decision model that enforces your priority instructions"
    ));
    if needs_instructions {
        ui.emit_above(&format!(
            "  {} active priority instruction(s) — the decision model needs at least one",
            instructions_active
        ));
    }
    for (index, (label, _)) in rows.iter().enumerate() {
        ui.emit_above(&format!("  [{}] {}", index + 1, label));
    }
    ui.emit_above("Your message is held — it is not lost and sends once this is set up.");

    let answer = read_line().await;
    let choice = answer
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|idx| rows.get(idx))
        .map(|(_, choice)| match choice {
            GateChoice::Connect => GateChoice::Connect,
            GateChoice::PickModel => GateChoice::PickModel,
            GateChoice::AddInstruction => GateChoice::AddInstruction,
            GateChoice::Cancel => GateChoice::Cancel,
        });
    // Anything unreadable (or Enter) is cancel: the safe direction keeps the text.
    choice.unwrap_or(GateChoice::Cancel)
}

async fn read_line() -> String {
    use tokio::io::AsyncBufReadExt;
    let mut reader = tokio::io::BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    let _ = reader.read_line(&mut line).await;
    line
}
