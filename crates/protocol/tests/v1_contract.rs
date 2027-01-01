use chrono::Utc;
use devbridge_domain::ErrorCode;
use devbridge_protocol::InnerMessage;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("v1")
        .join("examples")
}

#[test]
fn valid_v1_fixtures_roundtrip() -> TestResult {
    let dir = examples_dir();
    for file in ["valid_session_request.json", "valid_info_request.json"] {
        let raw = std::fs::read(dir.join(file))?;
        let parsed = InnerMessage::decode_and_validate(&raw, Utc::now())?;
        let reencoded = parsed.encode()?;
        let reparsed = InnerMessage::decode_and_validate(&reencoded, Utc::now())?;
        assert_eq!(parsed, reparsed, "fixture {file} did not roundtrip cleanly");
    }
    Ok(())
}

#[test]
fn invalid_v1_fixtures_are_rejected() -> TestResult {
    let dir = examples_dir();

    let unknown_raw = std::fs::read(dir.join("invalid_unknown_kind.json"))?;
    let unknown_err = InnerMessage::decode_and_validate(&unknown_raw, Utc::now()).err();
    assert_eq!(
        unknown_err.map(|e| e.code()),
        Some(ErrorCode::ProtocolViolation)
    );

    let expired_raw = std::fs::read(dir.join("invalid_expired.json"))?;
    let expired_err = InnerMessage::decode_and_validate(&expired_raw, Utc::now()).err();
    assert_eq!(
        expired_err.map(|e| e.code()),
        Some(ErrorCode::MessageExpired)
    );

    Ok(())
}

#[test]
fn chunk_timing_is_optional_for_legacy_ack() -> TestResult {
    let id = devbridge_domain::RequestId::new();
    let old = serde_json::json!({"transfer_id":id,"confirmed_offset":4096});
    let ack: devbridge_protocol::TransferChunkAckBody = serde_json::from_value(old.clone())?;
    assert!(ack.timing.is_none());
    assert_eq!(serde_json::to_value(&ack)?, old);
    Ok(())
}

#[test]
fn upload_window_negotiation_and_parts_are_backward_compatible() -> TestResult {
    let id = devbridge_domain::RequestId::new();
    let old_offer = serde_json::json!({"transfer_id":id,"target_exists":false,"existing_size":null,"existing_sha256":null,"confirmed_offset":0});
    let ack: devbridge_protocol::TransferOfferAckBody = serde_json::from_value(old_offer.clone())?;
    assert!(ack.upload_window_chunks.is_none());
    assert!(ack.compact_file_frames.is_none());
    assert_eq!(serde_json::to_value(ack)?, old_offer);
    let old_chunk = serde_json::json!({"transfer_id":id,"offset":0,"data_b64":"AQ=="});
    let chunk: devbridge_protocol::TransferChunkBody = serde_json::from_value(old_chunk.clone())?;
    assert!(chunk.window.is_none());
    assert_eq!(chunk.data, [1]);
    assert!(format!("{chunk:?}").contains("payload_bytes"));
    assert_eq!(serde_json::to_value(chunk)?, old_chunk);
    let mut malformed = old_chunk.clone();
    malformed["data_b64"] = serde_json::json!("%%%not-base64");
    assert!(serde_json::from_value::<devbridge_protocol::TransferChunkBody>(malformed).is_err());
    let part = devbridge_protocol::UploadWindowPart { index: 0, count: 4 };
    assert!(part.validate(44 * 1024).is_ok());
    assert!(part.validate(44 * 1024 + 1).is_err());
    assert!(devbridge_protocol::UploadWindowPart { index: 4, count: 4 }
        .validate(1)
        .is_err());
    Ok(())
}

#[test]
fn task_execution_evidence_rejects_unconfirmed_success() -> Result<(), Box<dyn std::error::Error>> {
    use chrono::Utc;
    use devbridge_domain::{RequestId, TaskId, TaskState};
    use devbridge_protocol::{TaskExecutionEvidence, TaskStatusBody};
    let mut status = TaskStatusBody {
        task_id: TaskId::new(),
        state: TaskState::Succeeded,
        exit_code: Some(0),
        evidence: Some(TaskExecutionEvidence {
            ordinary_fixed_action: None,
            request_id: RequestId::new(),
            action_name: "build".into(),
            approval_confirmed: Some(true),
            process_started_at: Some(Utc::now()),
            state_matches_persisted: true,
            terminal_recorded_at: Some(Utc::now()),
            successful_exit: Some(true),
            saved_output_bytes: Some(0),
            output_truncated: Some(false),
        }),
    };
    status.verify_evidence()?;
    let e = status.evidence.as_mut().ok_or("missing fixture")?;
    e.state_matches_persisted = false;
    assert!(status.verify_evidence().is_err());
    status.evidence = None;
    status.verify_evidence()?;
    Ok(())
}

#[test]
fn compact_file_frames_roundtrip_and_save_wire_bytes() -> TestResult {
    use chrono::Duration;
    use devbridge_domain::{RequestId, SessionId};
    use devbridge_protocol::{MessageBody, TransferChunkBody, UploadWindowPart};
    let now = Utc::now();
    let mut state = 0x9e3779b9u32;
    let random: Vec<u8> = (0..44 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    for bytes in [vec![b'a'; 44 * 1024], random] {
        let msg = InnerMessage {
            session_id: SessionId::new(),
            request_id: RequestId::new(),
            seq: 1,
            deadline: now + Duration::seconds(60),
            body: MessageBody::TransferChunk(TransferChunkBody {
                transfer_id: RequestId::new(),
                offset: 0,
                data: bytes.clone(),
                window: Some(UploadWindowPart { index: 0, count: 2 }),
            }),
        };
        let old = msg.encode()?;
        let compact = msg.encode_compact_file()?;
        assert!(compact.len() * 100 < old.len() * 80);
        if bytes[0..1024].iter().all(|b| *b == b'a') {
            assert!(compact.len() < 2048);
        }
        assert_eq!(InnerMessage::decode_and_validate(&compact, now)?, msg);
        for end in [1, compact.len() - 1] {
            assert!(InnerMessage::decode_and_validate(&compact[..end], now).is_err());
        }
    }
    Ok(())
}

#[test]
fn compact_frame_rejects_expansion_trailing_and_non_file_metadata() -> TestResult {
    use chrono::Duration;
    use devbridge_domain::{RequestId, SessionId};
    use devbridge_protocol::{FilePullResponseBody, MessageBody};
    let now = Utc::now();
    let msg = InnerMessage {
        session_id: SessionId::new(),
        request_id: RequestId::new(),
        seq: 1,
        deadline: now + Duration::seconds(60),
        body: MessageBody::FilePullResponse(FilePullResponseBody {
            window_remaining: None,
            path: "中文.txt".into(),
            offset: 0,
            total_size: 32768,
            sha256: String::new(),
            eof: false,
            data: vec![7; 32768],
        }),
    };
    let frame = msg.encode_compact_file()?;
    assert_eq!(&frame[..4], b"DBF1");
    assert_eq!(frame[4], 1);
    assert_eq!(InnerMessage::decode_and_validate(&frame, now)?, msg);
    let mut over = frame.clone();
    over[7..11].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(InnerMessage::decode_and_validate(&over, now).is_err());
    let mut expansion = frame.clone();
    expansion[7..11].copy_from_slice(&8192u32.to_be_bytes());
    assert!(InnerMessage::decode_and_validate(&expansion, now).is_err());
    let mut trailing = frame.clone();
    trailing.push(0);
    assert!(InnerMessage::decode_and_validate(&trailing, now).is_err());
    let mut codec = frame.clone();
    codec[4] = 2;
    assert!(InnerMessage::decode_and_validate(&codec, now).is_err());
    let mut control = frame;
    control[5..7].copy_from_slice(&0u16.to_be_bytes());
    assert!(InnerMessage::decode_and_validate(&control, now).is_err());
    assert!(InnerMessage::decode_and_validate(
        &msg.encode_compact_file()?,
        now + Duration::seconds(61)
    )
    .is_err());
    Ok(())
}

#[test]
fn download_window_and_p2p_descriptions_are_bounded() -> TestResult {
    use chrono::Duration;
    use devbridge_domain::{RequestId, SessionId};
    use devbridge_protocol::{
        FilePullRequestBody, FilePullResponseBody, MessageBody, P2pFileOfferBody,
        PublicFileCandidates,
    };
    let now = Utc::now();
    let mut msg = InnerMessage {
        session_id: SessionId::new(),
        request_id: RequestId::new(),
        seq: 1,
        deadline: now + Duration::seconds(60),
        body: MessageBody::FilePullRequest(FilePullRequestBody {
            root_id: "PROJECT".into(),
            path: "fixture".into(),
            offset: 0,
            limit: 32768,
            compact_file_frames: Some(true),
            pull_window_chunks: Some(16),
        }),
    };
    // The wire accepts the negotiated burst maximum; the application still
    // limits legacy/relay peers to their negotiated smaller windows.
    assert_eq!(InnerMessage::decode_and_validate(&msg.encode()?, now)?, msg);
    if let MessageBody::FilePullRequest(ref mut request) = msg.body {
        request.pull_window_chunks = Some(17);
    }
    assert!(InnerMessage::decode_and_validate(&msg.encode()?, now).is_err());
    if let MessageBody::FilePullRequest(ref mut request) = msg.body {
        request.pull_window_chunks = Some(0);
    }
    assert!(InnerMessage::decode_and_validate(&msg.encode()?, now).is_err());
    msg.body = MessageBody::FilePullResponse(FilePullResponseBody {
        window_remaining: Some(1),
        path: "fixture".into(),
        offset: 0,
        total_size: 0,
        sha256: String::new(),
        data: Vec::new(),
        eof: true,
    });
    assert!(InnerMessage::decode_and_validate(&msg.encode()?, now).is_err());
    let offer = P2pFileOfferBody {
        nonce: RequestId::new(),
        sdp: Some("fixture-secret".repeat(2000)),
    };
    assert!(!format!("{offer:?}").contains("fixture-secret"));
    msg.body = MessageBody::P2pFileOffer(offer);
    assert!(InnerMessage::decode_and_validate(&msg.encode()?, now).is_err());
    let addr = "8.8.8.8:12345".parse()?;
    let offer = PublicFileCandidates {
        nonce: RequestId::new(),
        endpoints: vec![addr; 5],
    };
    assert!(!format!("{offer:?}").contains("8.8.8.8"));
    msg.body = MessageBody::PublicFileOffer(offer);
    assert!(InnerMessage::decode_and_validate(&msg.encode()?, now).is_err());
    msg.body = MessageBody::PublicFileAnswer(PublicFileCandidates {
        nonce: RequestId::new(),
        endpoints: vec!["[2606:4700::1]:12345".parse()?],
    });
    assert_eq!(InnerMessage::decode_and_validate(&msg.encode()?, now)?, msg);
    Ok(())
}
