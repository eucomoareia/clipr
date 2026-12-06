//! Stream de video do PipeWire: negocia o formato com o GNOME (dmabuf na GPU
//! de preferencia, memoria comum como reserva) e entrega cada quadro ao motor.

use super::gpu::{fourcc, DmabufPlane, Gpu};
use super::Engine;
use pipewire as pw;
use pw::spa;
use spa::pod::{ChoiceValue, Object, Property, PropertyFlags, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};
use std::cell::RefCell;
use std::rc::Rc;

use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::VideoFormat;

/// Formatos aceitos: (formato do PipeWire, fourcc do DRM, vem em BGR?)
const FORMATS: [(VideoFormat, u32, bool); 4] = [
    (VideoFormat::BGRx, fourcc(b"XR24"), true),
    (VideoFormat::BGRA, fourcc(b"AR24"), true),
    (VideoFormat::RGBx, fourcc(b"XB24"), false),
    (VideoFormat::RGBA, fourcc(b"AB24"), false),
];

pub fn serialize(value: Value) -> Vec<u8> {
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &value)
        .expect("pod")
        .0
        .into_inner()
}

fn prop(key: FormatProperties, value: Value) -> Property {
    Property::new(key.as_raw(), value)
}

fn format_pod(
    format: VideoFormat,
    modifiers: &[u64],
    width: u32,
    height: u32,
    fps: u32,
) -> Vec<u8> {
    let mut props = vec![
        prop(
            FormatProperties::MediaType,
            Value::Id(Id(MediaType::Video.as_raw())),
        ),
        prop(
            FormatProperties::MediaSubtype,
            Value::Id(Id(MediaSubtype::Raw.as_raw())),
        ),
        prop(
            FormatProperties::VideoFormat,
            Value::Id(Id(format.as_raw())),
        ),
    ];
    if !modifiers.is_empty() {
        let mods: Vec<i64> = modifiers.iter().map(|m| *m as i64).collect();
        props.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: mods[0],
                    alternatives: mods,
                },
            ))),
        });
    }
    props.push(prop(
        FormatProperties::VideoSize,
        Value::Choice(ChoiceValue::Rectangle(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Rectangle { width, height },
                min: Rectangle {
                    width: 1,
                    height: 1,
                },
                max: Rectangle {
                    width: 8192,
                    height: 8192,
                },
            },
        ))),
    ));
    props.push(prop(
        FormatProperties::VideoFramerate,
        Value::Choice(ChoiceValue::Fraction(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Fraction { num: fps, denom: 1 },
                min: Fraction { num: 0, denom: 1 },
                max: Fraction {
                    num: 1000,
                    denom: 1,
                },
            },
        ))),
    ));
    serialize(Value::Object(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: props,
    }))
}

/// Primeiro os formatos com dmabuf (os modificadores que a GPU importa),
/// depois os mesmos sem modificador, para memoria comum.
fn all_formats(gpu: &Gpu, width: u32, height: u32, fps: u32) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for (fmt, cc, _) in FORMATS {
        let mods = gpu.modifiers(cc);
        if !mods.is_empty() {
            out.push(format_pod(fmt, &mods, width, height, fps));
        }
    }
    for (fmt, _, _) in FORMATS {
        out.push(format_pod(fmt, &[], width, height, fps));
    }
    out
}

fn buffers_pod(dmabuf: bool) -> Vec<u8> {
    let types = if dmabuf {
        1 << spa::sys::SPA_DATA_DmaBuf
    } else {
        (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr)
    };
    serialize(Value::Object(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![Property::new(
            spa::sys::SPA_PARAM_BUFFERS_dataType,
            Value::Int(types),
        )],
    }))
}

/// Formato combinado com o GNOME.
#[derive(Clone, Copy, Debug)]
pub struct Negotiated {
    pub width: i32,
    pub height: i32,
    pub fourcc: u32,
    pub bgr: bool,
    pub modifier: Option<u64>,
}

pub struct VideoStream {
    _stream: pw::stream::StreamRc,
    _listener: pw::stream::StreamListener<()>,
}

pub fn connect(
    core: &pw::core::CoreRc,
    node_id: u32,
    engine: Rc<RefCell<Engine>>,
    size_hint: (u32, u32),
) -> Result<VideoStream, String> {
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "clipr-video",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
            *pw::keys::APP_NAME => "clipr",
        },
    )
    .map_err(|e| format!("pipewire (video): {e}"))?;

    let format: Rc<RefCell<Option<Negotiated>>> = Rc::new(RefCell::new(None));
    let fmt_param = format.clone();
    let eng_param = engine.clone();
    let fmt_proc = format;
    let eng_proc = engine.clone();

    let listener = stream
        .add_local_listener::<()>()
        .state_changed({
            let engine = engine.clone();
            move |_, _, _, new| {
                if let pw::stream::StreamState::Error(e) = new {
                    engine.borrow_mut().fail(format!("video stream: {e}"));
                }
            }
        })
        .param_changed(move |stream, _, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            let Some(&(_, cc, bgr)) = FORMATS.iter().find(|f| f.0 == info.format()) else {
                engine_fail(
                    &eng_param,
                    format!("unexpected video format: {:?}", info.format()),
                );
                return;
            };
            let dmabuf = info
                .flags()
                .contains(spa::param::video::VideoFlags::MODIFIER);
            let neg = Negotiated {
                width: info.size().width as i32,
                height: info.size().height as i32,
                fourcc: cc,
                bgr,
                modifier: dmabuf.then(|| info.modifier()),
            };
            eprintln!(
                "video: {}x{} {:?}, {}",
                neg.width,
                neg.height,
                info.format(),
                if dmabuf {
                    "dmabuf (GPU)"
                } else {
                    "regular memory"
                }
            );
            *fmt_param.borrow_mut() = Some(neg);
            // Em duas linhas: no `if let`, o emprestimo do RefCell duraria ate
            // o fim do bloco e o `fail` emprestaria de novo (panic).
            let result = eng_param.borrow_mut().on_format(neg);
            if let Err(e) = result {
                eng_param.borrow_mut().fail(e);
                return;
            }
            let bytes = buffers_pod(dmabuf);
            if let Some(pod) = spa::pod::Pod::from_bytes(&bytes) {
                let _ = stream.update_params(&mut [pod]);
            }
        })
        .process(move |stream, _| {
            // Fica so com o quadro mais novo; os outros voltam para o GNOME.
            let mut newest = None;
            while let Some(b) = stream.dequeue_buffer() {
                newest = Some(b);
            }
            let Some(mut buffer) = newest else { return };
            let Some(neg) = *fmt_proc.borrow() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(first) = datas.first() else { return };
            if first
                .chunk()
                .flags()
                .contains(spa::buffer::ChunkFlags::CORRUPTED)
            {
                return;
            }
            let mut eng = eng_proc.borrow_mut();
            let result = if first.type_() == spa::buffer::DataType::DmaBuf {
                let planes: Vec<DmabufPlane> = datas
                    .iter()
                    .map(|d| DmabufPlane {
                        fd: d.fd(),
                        offset: d.chunk().offset(),
                        stride: d.chunk().stride() as u32,
                    })
                    .collect();
                eng.gpu.import_dmabuf(neg.fourcc, neg.modifier, &planes)
            } else {
                let d = &mut datas[0];
                let (size, offset, stride) = (
                    d.chunk().size() as usize,
                    d.chunk().offset() as usize,
                    d.chunk().stride(),
                );
                match d.data() {
                    Some(bytes) if size > 0 && bytes.len() >= offset + size => {
                        eng.gpu
                            .upload_memory(&bytes[offset..], stride as u32, neg.bgr);
                        Ok(())
                    }
                    _ => Ok(()),
                }
            };
            if let Err(e) = result {
                eng.fail(e);
            }
        })
        .register()
        .map_err(|e| format!("pipewire (video): {e}"))?;

    let fps = engine.borrow().cfg.fps;
    let pods = all_formats(&engine.borrow().gpu, size_hint.0, size_hint.1, fps);
    let mut params: Vec<&spa::pod::Pod> = pods
        .iter()
        .filter_map(|b| spa::pod::Pod::from_bytes(b))
        .collect();
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node_id),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("pipewire (video): {e}"))?;
    Ok(VideoStream {
        _stream: stream,
        _listener: listener,
    })
}

fn engine_fail(engine: &Rc<RefCell<Engine>>, msg: String) {
    engine.borrow_mut().fail(msg);
}
