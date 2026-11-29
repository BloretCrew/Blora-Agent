use super::AgentCommands;
use blora_runtime::{RunOptions, Runtime};
use blora_types::{AgentId, SessionId};

pub(super) fn dispatch(
    runtime: &Runtime,
    command: AgentCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        AgentCommands::List { session } => {
            let parent = SessionId::parse(&session)?;
            for agent in runtime.list_subagents(&parent)? {
                println!(
                    "{}  {}  {}  {}",
                    agent.id,
                    agent.role,
                    agent.status,
                    agent.summary.as_deref().unwrap_or("-")
                );
            }
        }
        AgentCommands::Steer { id, message } => {
            let id = AgentId::parse(&id)?;
            runtime.steer_subagent(&id, &message)?;
            println!("queued for {id}");
        }
        AgentCommands::Cancel { id } => {
            let id = AgentId::parse(&id)?;
            runtime.cancel_subagent(&id)?;
            println!("cancel requested for {id}");
        }
        AgentCommands::Resume {
            id,
            prompt,
            mock,
            yes,
        } => {
            let agent_id = AgentId::parse(&id)?;
            let options = RunOptions {
                mock,
                auto_approve: yes,
                ..RunOptions::default()
            };
            let resumed = runtime.resume_subagent(&agent_id, &prompt, &options)?;
            println!("resumed {resumed}");
        }
    }
    Ok(())
}
