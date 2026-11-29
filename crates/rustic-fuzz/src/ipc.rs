//! `ipc-frame`: the broker/renderer, broker/network-process and
//! broker/GPU-process protocol decoders (`rustic-ipc`) over arbitrary frames from a hostile peer.
//! Decoding never panics, and the encoding is canonical: a frame that
//! decodes re-encodes to the same bytes.

use rustic_ipc::gpu::{Composite, GpuCommand, GpuEvent, Image};
use rustic_ipc::network::{ExchangeLimits, Head, NetworkCommand, NetworkEvent, Open};
use rustic_ipc::protocol::{
    BrokerMessage, DocumentGrant, FrameLayer, FrameRequest, RendererMessage, ResourceKind, Start,
    StorageArea, StorageOp, Surface,
};
use rustic_ipc::{Message, decode_frame, encode_frame};

use crate::Target;

pub(crate) struct IpcFrameTarget;

pub(crate) fn seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for id in 0..30u32 {
        let mut broker = vec![0u8];
        broker.extend(encode_frame(&BrokerMessage::Start(Start {
            command: format!("dump-{id}"),
            args: (0..id % 4).map(|n| n.to_string()).collect(),
            document: DocumentGrant {
                url: "https://a.test/".into(),
                bytes: vec![id as u8; id as usize],
                transport_charset: (id % 2 == 0).then(|| "utf-8".into()),
                local: id % 3 == 0,
                csp: vec!["default-src 'self'".into()],
                ..DocumentGrant::default()
            },
            fonts: Vec::new(),
            families: if id % 2 == 0 {
                vec!["sans-serif=Seed".to_owned()]
            } else {
                Vec::new()
            },
        })));
        seeds.push(broker);
        for message in [
            RendererMessage::Resource {
                id,
                url: format!("https://a.test/{id}.css"),
                kind: if id % 2 == 0 {
                    ResourceKind::Image
                } else {
                    ResourceKind::Script {
                        nonce: Some("n".into()),
                        parser_inserted: id % 3 == 0,
                        module: false,
                    }
                },
                max_bytes: u64::from(id) * 1000,
            },
            RendererMessage::Storage {
                id,
                area: StorageArea::Local,
                op: StorageOp::Set(vec![id as u16], vec![0xD800]),
            },
            RendererMessage::Done {
                status: (id % 3) as u8,
                output: vec![b'x'; id as usize],
            },
            RendererMessage::Frame {
                id,
                request: FrameRequest {
                    url: "about:srcdoc".into(),
                    srcdoc: Some("<p>".into()),
                    sandbox: (id % 2 == 0).then(|| vec!["allow-scripts".into()]),
                    width: id,
                    height: 150,
                },
            },
            RendererMessage::Surface(Surface {
                width: 1,
                height: 1,
                pixels: vec![0, 0, 0, 255],
                layers: vec![FrameLayer {
                    handle: id,
                    width: 1,
                    height: 1,
                    coverage: vec![id as u8],
                    ..FrameLayer::default()
                }],
            }),
        ] {
            let mut renderer = vec![1u8];
            renderer.extend(encode_frame(&message));
            seeds.push(renderer);
        }
        let id = u64::from(id);
        for command in [
            NetworkCommand::Open(Box::new(Open {
                id,
                method: "GET".into(),
                url: format!("https://a.test/{id}"),
                headers: vec![("Accept".into(), b"*/*".to_vec())],
                body: vec![b'b'; (id % 5) as usize],
                address: "127.0.0.1:8443".into(),
                partition: "https://a.test".into(),
                limits: ExchangeLimits {
                    window: id * 1024,
                    total_ms: (id % 2 == 0).then_some(id),
                    ..ExchangeLimits::default()
                },
            })),
            NetworkCommand::Credit { id, bytes: id * 7 },
        ] {
            let mut frame = vec![2u8];
            frame.extend(encode_frame(&command));
            seeds.push(frame);
        }
        for event in [
            NetworkEvent::Head(Box::new(Head {
                id,
                version: if id % 2 == 0 { 11 } else { 20 },
                status: 200 + id as u16,
                reason: b"OK".to_vec(),
                headers: vec![("Content-Type".into(), b"text/html".to_vec())],
            })),
            NetworkEvent::Body {
                id,
                bytes: vec![id as u8; id as usize],
            },
            NetworkEvent::Failed {
                id,
                code: (id % 12) as u16,
                detail: (id % 3) as u16,
            },
        ] {
            let mut frame = vec![3u8];
            frame.extend(encode_frame(&event));
            seeds.push(frame);
        }
        let command = GpuCommand::Composite(Box::new(Composite {
            id,
            page: Surface {
                width: 2,
                height: 1,
                pixels: vec![255; 8],
                layers: vec![FrameLayer {
                    handle: (id % 2) as u32,
                    x: (id % 2) as u32,
                    width: 1,
                    height: 1,
                    coverage: vec![id as u8],
                    ..FrameLayer::default()
                }],
            },
            frames: vec![Image {
                width: 1,
                height: 1,
                pixels: vec![0, 0, id as u8, 255],
            }],
        }));
        let mut frame = vec![4u8];
        frame.extend(encode_frame(&command));
        seeds.push(frame);
        for event in [
            GpuEvent::Composited {
                id,
                width: 1,
                height: 1,
                pixels: vec![id as u8, 0, 0, 255],
            },
            GpuEvent::Failed { id },
        ] {
            let mut frame = vec![5u8];
            frame.extend(encode_frame(&event));
            seeds.push(frame);
        }
    }
    seeds
}

fn canonical<M: Message>(payload: &[u8]) -> Result<(), String> {
    if let Ok(message) = decode_frame::<M>(payload) {
        if encode_frame(&message) != payload {
            return Err("a decoded frame re-encodes differently".into());
        }
    }
    Ok(())
}

impl Target for IpcFrameTarget {
    fn name(&self) -> &'static str {
        "ipc-frame"
    }

    fn max_len(&self) -> usize {
        4096
    }

    fn dictionary(&self) -> &'static [&'static [u8]] {
        &[
            b"\x01\x00",
            b"\x02\x00",
            b"\x03\x00",
            b"\x04\x00",
            b"\x05\x00",
            b"\x00\x00\x00\x00",
            b"\xff\xff\xff\xff",
            b"\x01",
            b"\x02",
        ]
    }

    fn check(&self, input: &[u8]) -> Result<(), String> {
        let Some((&side, payload)) = input.split_first() else {
            return Ok(());
        };
        match side % 6 {
            0 => canonical::<BrokerMessage>(payload),
            1 => canonical::<RendererMessage>(payload),
            2 => canonical::<NetworkCommand>(payload),
            3 => canonical::<NetworkEvent>(payload),
            4 => canonical::<GpuCommand>(payload),
            _ => canonical::<GpuEvent>(payload),
        }
    }
}
