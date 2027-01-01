//! Independent local owner console and attachment client. The owner runs the
//! workspace outside an assistance terminal. Remote attachments cannot invoke
//! owner commands or inherit approval on the next connection.
use super::SafeTerminalText;
use agentlink_domain::{DomainError, ErrorCode, RequestId, TerminalState};
use clap::Subcommand;
use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::PathBuf,
    time::Duration,
};

#[derive(Debug, Subcommand)]
pub enum WorkspaceCommand {
    /// Inspect only this local terminal; does not grant existing-window access.
    InspectLocalTerminal,
    /// Start a named, independent shell in an owner-local foreground terminal.
    Run {
        #[arg(long)]
        name: String,
        #[arg(long)]
        directory: PathBuf,
    },
    /// Request temporary access to an existing owner workspace; approval is local.
    Attach {
        #[arg(long)]
        name: String,
    },
}

fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "terminal workspace requires native Unix or Windows support",
    )
}

#[cfg(any(unix, windows))]
fn lines() -> Result<tokio::sync::mpsc::Receiver<io::Result<String>>, DomainError> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    std::thread::Builder::new()
        .name("workspace-input".into())
        .spawn(move || {
            for line in io::stdin().lock().lines() {
                let failed = line.is_err();
                if tx.blocking_send(line).is_err() || failed {
                    break;
                }
            }
        })
        .map_err(|_| unavailable())?;
    Ok(rx)
}

pub async fn execute(
    command: WorkspaceCommand,
    json: bool,
    request_id: RequestId,
) -> Result<(), DomainError> {
    if matches!(command, WorkspaceCommand::InspectLocalTerminal) {
        let report = agentlink_runtime::local_terminal_probe::inspect_current_terminal();
        let value = serde_json::to_value(report).map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "cannot encode terminal readiness")
        })?;
        if json {
            super::print_json_ok(request_id, value);
        } else {
            println!("{value}");
        }
        return Ok(());
    }
    if json {
        return Err(DomainError::invalid_argument(
            "terminal workspace is an interactive operation",
        ));
    }
    #[cfg(any(unix, windows))]
    return match command {
        WorkspaceCommand::Run { name, directory } => run(name, directory).await,
        WorkspaceCommand::Attach { name } => attach(name).await,
        WorkspaceCommand::InspectLocalTerminal => Err(unavailable()),
    };
    #[cfg(not(any(unix, windows)))]
    {
        let _ = command;
        Err(unavailable())
    }
}

#[cfg(any(unix, windows))]
fn show(display: &mut SafeTerminalText, data: &[u8]) -> Result<(), DomainError> {
    print!("{}", display.feed(data));
    io::stdout()
        .flush()
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "cannot display workspace output"))
}
#[cfg(any(unix, windows))]
enum OwnerInput {
    Line(String),
    Secret(String),
    BeginSecret(tokio::sync::oneshot::Sender<()>),
}
#[cfg(any(unix, windows))]
fn owner_lines() -> Result<tokio::sync::mpsc::Receiver<io::Result<OwnerInput>>, DomainError> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    std::thread::Builder::new()
        .name("workspace-owner-input".into())
        .spawn(move || loop {
            let mut line = String::new();
            let value = match io::stdin().read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line == ":secret" {
                        let (ack, confirmed) = tokio::sync::oneshot::channel();
                        if tx.blocking_send(Ok(OwnerInput::BeginSecret(ack))).is_err()
                            || confirmed.blocking_recv().is_err()
                        {
                            break;
                        }
                        rpassword::prompt_password("隐藏输入（不会回显）: ").map(OwnerInput::Secret)
                    } else {
                        Ok(OwnerInput::Line(line.to_owned()))
                    }
                }
                Err(e) => Err(e),
            };
            let failed = value.is_err();
            if tx.blocking_send(value).is_err() || failed {
                break;
            }
        })
        .map_err(|_| unavailable())?;
    Ok(rx)
}
#[cfg(any(unix, windows))]
fn input_line(line: &str) -> Vec<u8> {
    format!(
        "{line}{}",
        agentlink_protocol::TerminalLineEnding::for_current_platform().as_str()
    )
    .into_bytes()
}

#[cfg(any(unix, windows))]
async fn run(name: String, directory: PathBuf) -> Result<(), DomainError> {
    use agentlink_session_core::terminal_workspace::{self, OwnerCommand, OwnerEvent};
    // No hidden start, daemon mode, or backend auto-restart: the foreground
    // owner console is the only source of attachment confirmation and stop.
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "请在目标电脑本机终端交互式启动独立工作台",
        ));
    }
    let endpoint = terminal_workspace::endpoint(&name)?;
    let config = agentlink_runtime::TerminalConfig::for_project(&directory)?;
    let mut input = owner_lines()?;
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let (events, mut output) = tokio::sync::mpsc::channel(16);
    eprintln!("本机工作台 {name}。保持本窗口打开；输入命令由本机 shell 执行。输出仅显示可读文本。");
    eprintln!(
        "接入控制：:allow <请求编号>、:deny <请求编号>、:detach 解除控制、:stop 关闭工作台。密码或验证码请先输入 :secret 使用隐藏输入。"
    );
    eprintln!("本机输入会立即解除远程接入；不会向新接入者公开历史输出。");
    let task = terminal_workspace::run(&endpoint, config, rx, events);
    tokio::pin!(task);
    let mut display = SafeTerminalText::default();
    loop {
        tokio::select! {biased;
            result=&mut task=>return result,
            _=tokio::signal::ctrl_c()=>{tokio::select!{result=&mut task=>return result,_=tx.send(OwnerCommand::Stop)=>{}}return task.await;},
            line=input.recv()=>{
                let command=match line{
                    Some(Ok(OwnerInput::Line(ref line))) if line==":stop"=>OwnerCommand::Stop,
                    Some(Ok(OwnerInput::Line(ref line))) if line==":detach"=>OwnerCommand::Detach,
                    Some(Ok(OwnerInput::Line(ref line))) if line.starts_with(":allow ")||line.starts_with(":deny ")=>{
                        let (approve,value)=if let Some(v)=line.strip_prefix(":allow "){(true,v)}else{(false,line.strip_prefix(":deny ").unwrap_or_default())};
                        let Ok(id)=RequestId::parse(value.trim())else{eprintln!("请求编号不正确");continue;};
                        if approve{OwnerCommand::Approve(id)}else{OwnerCommand::Deny(id)}
                    }
                    Some(Ok(OwnerInput::BeginSecret(ack)))=>OwnerCommand::TakeControl(ack),
                    Some(Ok(OwnerInput::Line(line)|OwnerInput::Secret(line)))=>OwnerCommand::Input(input_line(&line)),
                    _=>OwnerCommand::Stop,
                };
                let stop=matches!(command,OwnerCommand::Stop);
                // The server future is polled in this loop, never block it on a full queue.
                if tx.try_send(command).is_err(){eprintln!("工作台正在处理输入，请稍后重试");continue;}
                if stop{return task.await;}
            },
            event=output.recv()=>match event{
                Some(OwnerEvent::AttachRequested(id))=>eprintln!("本机同账户客户端接入请求 {id}（尚未确认具体操作者），仅当已核实来源时输入 :allow {id}，否则 :deny {id}。"),
                Some(OwnerEvent::Attached(_))=>eprintln!("已批准本次临时接入；本机输入或 :detach 可立即解除。"),
                Some(OwnerEvent::Detached)=>eprintln!("远程接入已解除，本机终端继续运行。"),
                Some(OwnerEvent::Output(bytes))=>show(&mut display,&bytes)?,
                Some(OwnerEvent::Exit(code))=>eprintln!("本机 shell 已退出：{code:?}"),
                Some(OwnerEvent::Notice(message))=>eprintln!("{message}"),
                None=>return task.await,
            }
        }
    }
}

#[cfg(any(unix, windows))]
async fn attach(name: String) -> Result<(), DomainError> {
    use agentlink_session_core::terminal_workspace::{self, Client};
    eprintln!(
        "等待本机工作台拥有者批准接入；输入 :detach 或关闭当前连接只解除接入，不会关闭本机 shell。"
    );
    let endpoint = terminal_workspace::endpoint(&name)?;
    let mut client = tokio::select! {result=Client::attach(&endpoint)=>result?,_=tokio::signal::ctrl_c()=>return Ok(())};
    let mut input = lines()?;
    let mut display = SafeTerminalText::default();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let outcome:Result<(),DomainError>=async{
        loop{
            tokio::select!{biased;
                _=tokio::signal::ctrl_c()=>break Ok(()),
                line=input.recv()=>match line{
                    Some(Ok(line)) if line==":detach"=>break Ok(()),
                    Some(Ok(line))=>client.input(input_line(&line)).await?,
                    // A transport EOF is attachment end, never send EOF to owner's shell.
                    None=>break Ok(()),
                    Some(Err(_))=>break Err(DomainError::new(ErrorCode::InternalError,"attachment input failed")),
                },
                _=tick.tick()=>{
                    let result=client.read().await?;
                    if result.gap{eprintln!("接入期间的部分输出已丢失");display=SafeTerminalText::default();}
                    show(&mut display,&result.data)?;
                    if result.state!=TerminalState::Running{break Ok(());}
                }
            }
        }
    }.await;
    let detached = client.detach().await;
    outcome.and(detached)
}
