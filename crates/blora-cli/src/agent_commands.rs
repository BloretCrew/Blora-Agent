use blora_types::AgentId;
use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub(crate) enum AgentCommands {
    Resume {
        id: String,
        prompt: String,
        #[arg(long)]
        yes: bool,
    },
    List {
        #[arg(long)]
        session: String,
    },
    Steer {
        id: String,
        message: String,
    },
    Cancel {
        id: String,
    },
    Message {
        id: String,
        text: String,
        #[arg(long)]
        from: String,
        #[arg(long, default_value = "queue", value_parser = ["queue", "wake"])]
        delivery: String,
        #[arg(long)]
        message_id: Option<String>,
    },
    Messages {
        id: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        show_body: bool,
    },
    FollowUp {
        id: String,
        prompt: String,
        #[arg(long)]
        request_key: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    TeamBoard {
        session: String,
        #[arg(default_value = "list")]
        command: String,
    },
}

pub(crate) fn dispatch(
    client: &blora_tui::daemon_client::DaemonClient,
    command: AgentCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        AgentCommands::List { session } => {
            let agents = client.list_agent_details(&session)?;
            for agent in agents {
                println!(
                    "{}  {}  {}  {}",
                    agent.agent_id,
                    agent.role,
                    agent.status,
                    agent.summary.as_deref().unwrap_or("-")
                );
            }
        }
        AgentCommands::Steer { id, message } => {
            let response = client.steer_agent(&id, &message)?;
            println!("queued for {}", response.agent_id);
        }
        AgentCommands::Cancel { id } => {
            let response = client.cancel_agent(&id)?;
            if response.cancel_requested() {
                println!("cancel requested for {id}");
            } else if response.terminal() {
                println!("agent {id} is already terminal");
            } else {
                return Err(format!("agent {id} did not accept cancellation").into());
            }
        }
        AgentCommands::Resume { id, prompt, yes } => {
            let agent_id = AgentId::parse(&id)?;
            let response = client.resume_agent_with_permission(agent_id.as_str(), &prompt, yes)?;
            let run = response
                .run_id
                .ok_or("daemon did not return a resumed run id")?;
            println!("resumed {run}");
        }
        AgentCommands::Message {
            id,
            text,
            from,
            delivery,
            message_id,
        } => {
            let agent_id = AgentId::parse(&id)?;
            let sender = blora_types::SessionId::parse(&from)?;
            let key = message_id.unwrap_or_else(|| blora_types::EventId::generate().to_string());
            let response = client.send_agent_message(
                agent_id.as_str(),
                sender.as_str(),
                &key,
                &text,
                &delivery,
            )?;
            println!(
                "message {} {} ({key})",
                response["message_id"].as_i64().unwrap_or_default(),
                response["status"].as_str().unwrap_or("queued")
            );
        }
        AgentCommands::Messages {
            id,
            from,
            status,
            after,
            limit,
            show_body,
        } => {
            let agent_id = AgentId::parse(&id)?;
            let sender = blora_types::SessionId::parse(&from)?;
            let items = client.agent_inbox_filtered(
                agent_id.as_str(),
                after,
                limit,
                status.as_deref(),
                Some(sender.as_str()),
            )?;
            for item in items.messages {
                if show_body {
                    println!(
                        "{}  {}  {}",
                        item.id,
                        item.status,
                        item.text.as_deref().unwrap_or("")
                    );
                } else {
                    println!(
                        "{}  {}  {}",
                        item.id,
                        item.status,
                        item.message_kind.as_deref().unwrap_or("text")
                    );
                }
            }
        }
        AgentCommands::FollowUp {
            id,
            prompt,
            request_key,
            yes,
        } => {
            let agent_id = AgentId::parse(&id)?;
            let response =
                client.follow_up_agent(agent_id.as_str(), &prompt, request_key.as_deref(), yes)?;
            let task = response
                .task_id
                .ok_or("daemon did not return a follow-up task id")?;
            let run = response
                .run_id
                .ok_or("daemon did not return a follow-up run id")?;
            println!("task {task} run {run}");
        }
        AgentCommands::TeamBoard { .. } => {
            unreachable!("team board is dispatched via DaemonClient")
        }
    }
    Ok(())
}

pub(crate) fn dispatch_team_board(
    client: &blora_tui::daemon_client::DaemonClient,
    session: &str,
    command: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", client.team_board_command(session, command)?);
    Ok(())
}
