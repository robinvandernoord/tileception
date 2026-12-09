//! H.264 through the distribution's OpenH264 library, loaded when Tileception
//! starts sharing. Nothing is linked at build time: without the library,
//! windows are sent as tiles only.
//!
//! OpenH264 2.6 added fields to two structures the encoder exchanges, and
//! changed the library's name from `libopenh264.so.7` to `.so.8` for it. The
//! version the library reports decides which shape is used; a version not
//! listed here is refused instead of guessed at.
//!
//! This is the one place in the crate that calls foreign code. The
//! declarations follow `codec_api.h`, `codec_app_def.h` and `codec_def.h`;
//! the tests check their sizes against what a C compiler gave for the
//! headers of every release from 2.3.0 to 2.7.0 (2.3.0, 2.3.1, 2.4.0, 2.4.1,
//! 2.5.0, 2.6.0 and 2.7.0), which also all declare the same methods in the
//! same order. The libraries of 2.3.1 (Debian 12), 2.4.1 (Ubuntu 24.04) and
//! 2.6.0 (Debian 13) were also run through the codec tests; 2.5 and 2.7 were
//! checked by their headers only.

use std::{
    ffi::{c_int, c_long, c_uchar, c_uint, c_void},
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
};

use libloading::Library;

/// Tried in this order when no path is given.
const NAMES: [&str; 2] = ["libopenh264.so.8", "libopenh264.so.7"];

/// Names another library file, for trying versions and for tests; a path
/// that does not load leaves video off.
pub const LIBRARY_VARIABLE: &str = "TILECEPTION_OPENH264";

/// Which shape the encoder's structures have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// 2.3 to 2.5 (`libopenh264.so.7`).
    Before26,
    /// 2.6 and 2.7 (`libopenh264.so.8`): PSNR fields were added.
    From26,
}

/// The shape a library of this version has, when it is one that was checked.
fn shape(major: u32, minor: u32) -> Option<Shape> {
    match (major, minor) {
        (2, 3..=5) => Some(Shape::Before26),
        (2, 6 | 7) => Some(Shape::From26),
        _ => None,
    }
}

#[derive(Debug)]
pub enum LoadError {
    /// No library was found; what the loader said about the last one tried.
    Missing(String),
    /// The library lacks a function every version has.
    Incomplete(String),
    /// A version whose structures are not known here.
    Unknown { major: u32, minor: u32, revision: u32 },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Missing(error) => write!(formatter, "libopenh264 is not installed ({error})"),
            LoadError::Incomplete(error) => write!(formatter, "the library is not OpenH264 ({error})"),
            LoadError::Unknown { major, minor, revision } => {
                write!(formatter, "OpenH264 {major}.{minor}.{revision} is not a version Tileception knows")
            }
        }
    }
}

#[derive(Debug)]
pub struct CodecError(pub String);

impl std::fmt::Display for CodecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

// The interfaces: a pointer to a table of functions, each taking the pointer
// to that pointer first (`codec_api.h`, the C side of the C++ classes).

type EncoderHandle = *mut *const EncoderTable;
type DecoderHandle = *mut *const DecoderTable;

#[repr(C)]
struct EncoderTable {
    initialize: unsafe extern "C" fn(EncoderHandle, *const EncoderSettings) -> c_int,
    initialize_ext: *const c_void,
    get_default_params: *const c_void,
    uninitialize: unsafe extern "C" fn(EncoderHandle) -> c_int,
    encode_frame: unsafe extern "C" fn(EncoderHandle, *const SourcePicture, *mut c_void) -> c_int,
    encode_parameter_sets: *const c_void,
    // `int ForceIntraFrame(bool bIDR, int iLayerId = -1)`: the C++ default
    // is filled in by a C++ caller, not by the library, so a Rust caller
    // passes the layer itself (see `Encoder::force_key`). The C-style
    // listing in `codec_api.h` leaves the layer out; the class is what the
    // library implements.
    force_intra_frame: unsafe extern "C" fn(EncoderHandle, bool, c_int) -> c_int,
    set_option: unsafe extern "C" fn(EncoderHandle, c_int, *mut c_void) -> c_int,
    get_option: *const c_void,
}

#[repr(C)]
struct DecoderTable {
    initialize: unsafe extern "C" fn(DecoderHandle, *const DecoderSettings) -> c_long,
    uninitialize: unsafe extern "C" fn(DecoderHandle) -> c_long,
    decode_frame: *const c_void,
    decode_frame_no_delay:
        unsafe extern "C" fn(DecoderHandle, *const c_uchar, c_int, *mut *mut c_uchar, *mut BufferInfo) -> c_int,
    decode_frame2: *const c_void,
    flush_frame: *const c_void,
    decode_parser: *const c_void,
    decode_frame_ex: *const c_void,
    set_option: unsafe extern "C" fn(DecoderHandle, c_int, *mut c_void) -> c_long,
    get_option: *const c_void,
}

/// `SEncParamBase`.
#[repr(C)]
struct EncoderSettings {
    usage: c_int,
    width: c_int,
    height: c_int,
    bit_rate: c_int,
    rate_control: c_int,
    frame_rate: f32,
}

/// `SSourcePicture` as 2.6 has it. Older libraries read all but the last
/// three fields, which are in the same places.
#[repr(C)]
struct SourcePicture {
    format: c_int,
    stride: [c_int; 4],
    data: [*const c_uchar; 4],
    width: c_int,
    height: c_int,
    timestamp: i64,
    psnr: [bool; 3],
}

/// `SLayerBSInfo` before 2.6.
#[repr(C)]
#[derive(Clone, Copy)]
struct LayerBefore26 {
    temporal: c_uchar,
    spatial: c_uchar,
    quality: c_uchar,
    frame_type: c_int,
    layer_type: c_uchar,
    sub_sequence: c_int,
    nal_count: c_int,
    nal_lengths: *const c_int,
    bytes: *const c_uchar,
}

/// `SLayerBSInfo` from 2.6.
#[repr(C)]
#[derive(Clone, Copy)]
struct LayerFrom26 {
    layer: LayerBefore26,
    psnr: [f32; 3],
}

/// The most layers a frame has (`MAX_LAYER_NUM_OF_FRAME`).
const LAYERS: usize = 128;

/// `SFrameBSInfo`, around either kind of layer.
#[repr(C)]
struct FrameInfo<Layer> {
    layer_count: c_int,
    layers: [Layer; LAYERS],
    frame_type: c_int,
    size: c_int,
    timestamp: i64,
}

/// `SBufferInfo`.
#[repr(C)]
struct BufferInfo {
    status: c_int,
    in_timestamp: u64,
    out_timestamp: u64,
    width: c_int,
    height: c_int,
    format: c_int,
    stride: [c_int; 2],
    planes: [*mut c_uchar; 3],
}

/// `SDecodingParam`.
#[repr(C)]
struct DecoderSettings {
    file_name: *const c_void,
    cpu_load: c_uint,
    target_layer: c_uchar,
    concealment: c_int,
    parse_only: bool,
    property_size: c_uint,
    bitstream: c_int,
}

/// `OpenH264Version`.
#[repr(C)]
#[derive(Default)]
struct Version {
    major: c_uint,
    minor: c_uint,
    revision: c_uint,
    reserved: c_uint,
}

// Values from the headers, the same in every version listed in `shape`.
const CAMERA_VIDEO_REAL_TIME: c_int = 0;
const RC_BITRATE_MODE: c_int = 1;
const VIDEO_FORMAT_I420: c_int = 23;
const FRAME_INVALID: c_int = 0;
const FRAME_IDR: c_int = 1;
const FRAME_SKIPPED: c_int = 4;
/// `iLayerId` of `ForceIntraFrame`: every layer.
const ALL_LAYERS: c_int = -1;
const ENCODER_OPTION_TRACE_LEVEL: c_int = 25;
const DECODER_OPTION_TRACE_LEVEL: c_int = 9;
const LOG_QUIET: c_int = 0;
const CONCEAL_BY_COPYING: c_int = 2;
const BITSTREAM_DEFAULT: c_int = 1;

type CreateEncoder = unsafe extern "C" fn(*mut EncoderHandle) -> c_int;
type DestroyEncoder = unsafe extern "C" fn(EncoderHandle);
type CreateDecoder = unsafe extern "C" fn(*mut DecoderHandle) -> c_long;
type DestroyDecoder = unsafe extern "C" fn(DecoderHandle);
type GetVersion = unsafe extern "C" fn(*mut Version);

struct Loaded {
    create_encoder: CreateEncoder,
    destroy_encoder: DestroyEncoder,
    create_decoder: CreateDecoder,
    destroy_decoder: DestroyDecoder,
    shape: Shape,
    version: (u32, u32, u32),
    /// Keeps the functions above loaded; dropped last.
    _library: Library,
}

/// The loaded library. Cheap to copy; encoders and decoders keep it loaded.
#[derive(Clone)]
pub struct Codec(Arc<Loaded>);

impl Codec {
    /// Loads the library named by `TILECEPTION_OPENH264`, or else the
    /// system's.
    pub fn load() -> Result<Codec, LoadError> {
        match std::env::var_os(LIBRARY_VARIABLE) {
            Some(path) if !path.is_empty() => Codec::load_from(&[PathBuf::from(path)]),
            _ => Codec::load_from(&NAMES.map(PathBuf::from)),
        }
    }

    /// Loads the first of `candidates` that is there.
    pub fn load_from(candidates: &[PathBuf]) -> Result<Codec, LoadError> {
        let mut missing = String::from("nothing to try");
        for candidate in candidates {
            match open(candidate) {
                Ok(library) => return Codec::from_library(library),
                Err(error) => missing = error.to_string(),
            }
        }
        Err(LoadError::Missing(missing))
    }

    #[allow(unsafe_code, reason = "looks up OpenH264's C functions in the loaded library and asks its version")]
    fn from_library(library: Library) -> Result<Codec, LoadError> {
        let incomplete = |error: libloading::Error| LoadError::Incomplete(error.to_string());
        // SAFETY: each symbol is looked up by the name `codec_api.h` exports
        // it under and given the type declared there. The function pointers
        // are copied out of the `Symbol`s and stored next to the `Library`
        // in `Loaded`, which never hands them out and drops the library
        // last, so none outlives the code it points to.
        let (create_encoder, destroy_encoder, create_decoder, destroy_decoder, get_version) = unsafe {
            (
                *library.get::<CreateEncoder>(b"WelsCreateSVCEncoder\0").map_err(incomplete)?,
                *library.get::<DestroyEncoder>(b"WelsDestroySVCEncoder\0").map_err(incomplete)?,
                *library.get::<CreateDecoder>(b"WelsCreateDecoder\0").map_err(incomplete)?,
                *library.get::<DestroyDecoder>(b"WelsDestroyDecoder\0").map_err(incomplete)?,
                *library.get::<GetVersion>(b"WelsGetCodecVersionEx\0").map_err(incomplete)?,
            )
        };
        let mut version = Version::default();
        // SAFETY: `WelsGetCodecVersionEx` only writes the four numbers of
        // the `OpenH264Version` it is given, which `Version` mirrors.
        unsafe { get_version(&mut version) };
        let (major, minor, revision) = (version.major, version.minor, version.revision);
        let shape = shape(major, minor).ok_or(LoadError::Unknown { major, minor, revision })?;
        Ok(Codec(Arc::new(Loaded {
            create_encoder,
            destroy_encoder,
            create_decoder,
            destroy_decoder,
            shape,
            version: (major, minor, revision),
            _library: library,
        })))
    }

    /// The library's version, such as "2.4.1".
    pub fn version(&self) -> String {
        let (major, minor, revision) = self.0.version;
        format!("{major}.{minor}.{revision}")
    }
}

#[allow(unsafe_code, reason = "loading a shared library runs its initialisers")]
fn open(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: loading runs the library's initialisers. The path is the
    // distribution's OpenH264 or one the user named in the environment;
    // OpenH264's initialisers only set up its own tables.
    unsafe { Library::new(path) }
}

/// The largest picture an encoder is made for, in pixels on a side: H.264
/// level 5.2, the most OpenH264 encodes.
pub const LARGEST: (u32, u32) = (4096, 2304);

/// Whether a picture of this size can be encoded: even on both sides, and
/// neither tiny nor beyond what the library takes.
pub fn encodable(width: u32, height: u32) -> bool {
    width >= 16
        && height >= 16
        && width.is_multiple_of(2)
        && height.is_multiple_of(2)
        && width <= LARGEST.0
        && height <= LARGEST.1
}

/// One encoded frame.
pub struct Encoded<'a> {
    /// The H.264 bytes (Annex B), valid until the next frame is encoded.
    pub bytes: &'a [u8],
    /// A key frame: decodable without what came before.
    pub key: bool,
}

/// Either kind of frame information, as large as the library may write.
enum Output {
    Before26(Box<FrameInfo<LayerBefore26>>),
    From26(Box<FrameInfo<LayerFrom26>>),
}

pub struct Encoder {
    handle: EncoderHandle,
    codec: Codec,
    width: u32,
    height: u32,
    output: Output,
    frame: Vec<u8>,
}

// SAFETY: an OpenH264 encoder is not tied to the thread that made it; it
// must only not be used from two at once, which `&mut self` on every method
// ensures. The raw pointers in `output` point into the encoder's own
// buffers and are only read right after the call that set them.
#[allow(unsafe_code, reason = "the encoder handle is a raw pointer but may move between threads")]
unsafe impl Send for Encoder {}

/// An all-zero frame information: no layers.
#[allow(unsafe_code, reason = "the frame information is plain C data that starts out zeroed")]
fn empty<Layer>() -> Box<FrameInfo<Layer>> {
    // SAFETY: `FrameInfo` is made of integers, floats and raw pointers
    // only, for all of which zero bytes are a valid value.
    unsafe { Box::<FrameInfo<Layer>>::new_zeroed().assume_init() }
}

impl Encoder {
    /// An encoder for pictures of `width` by `height` (see `encodable`),
    /// aiming for `bit_rate` bits a second at up to `frame_rate` frames.
    /// Low delay: every picture given comes back at once, there are no
    /// B-frames, and only the first frame is a key frame unless one is
    /// asked for.
    #[allow(unsafe_code, reason = "creates and configures an OpenH264 encoder through its C interface")]
    pub fn new(codec: &Codec, width: u32, height: u32, bit_rate: u32, frame_rate: f32) -> Result<Encoder, CodecError> {
        if !encodable(width, height) {
            return Err(CodecError(format!("cannot encode {width}x{height}")));
        }
        let mut handle: EncoderHandle = ptr::null_mut();
        // SAFETY: `WelsCreateSVCEncoder` writes a new encoder's handle to
        // the pointer it is given, or leaves it null and returns non-zero.
        let created = unsafe { (codec.0.create_encoder)(&mut handle) };
        if created != 0 || handle.is_null() {
            return Err(CodecError(format!("OpenH264 made no encoder ({created})")));
        }
        let output = match codec.0.shape {
            Shape::Before26 => Output::Before26(empty()),
            Shape::From26 => Output::From26(empty()),
        };
        // From here on dropping `encoder` releases the handle.
        let encoder = Encoder { handle, codec: codec.clone(), width, height, output, frame: Vec::new() };
        let settings = EncoderSettings {
            usage: CAMERA_VIDEO_REAL_TIME,
            width: width as c_int,
            height: height as c_int,
            bit_rate: bit_rate.min(c_int::MAX as u32) as c_int,
            rate_control: RC_BITRATE_MODE,
            frame_rate,
        };
        let mut quiet = LOG_QUIET;
        // SAFETY: `handle` is the live encoder just created, and its table
        // is the library's own. `SetOption` with the trace level reads one
        // int; `Initialize` reads the `SEncParamBase` that `settings`
        // mirrors. Both are done with their arguments when they return.
        let initialized = unsafe {
            let table = &**handle;
            (table.set_option)(handle, ENCODER_OPTION_TRACE_LEVEL, ptr::from_mut(&mut quiet).cast());
            (table.initialize)(handle, &settings)
        };
        if initialized != 0 {
            return Err(CodecError(format!("OpenH264 refused {width}x{height} ({initialized})")));
        }
        Ok(encoder)
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Makes the next frame a key frame (an IDR frame, on every layer).
    /// False when the library refused.
    #[allow(unsafe_code, reason = "asks the OpenH264 encoder for a key frame through its C interface")]
    pub fn force_key(&mut self) -> bool {
        // SAFETY: `handle` is this live encoder. Every version accepted by
        // `shape` declares `int ForceIntraFrame(bool bIDR, int iLayerId =
        // -1)` (checked in the headers of 2.3.0 to 2.7.0), so it takes the
        // flag and the layer, and -1 means all layers. Passing no layer
        // would leave the register or stack slot of that argument to
        // whatever the caller held.
        let result = unsafe { ((**self.handle).force_intra_frame)(self.handle, true, ALL_LAYERS) };
        result == 0
    }

    /// Encodes one picture in I420: `luma` is `width` by `height` bytes,
    /// `blue` and `red` a quarter of that each. `when` is the picture's time
    /// in milliseconds, for the rate control. None when the encoder skipped
    /// the picture to hold its bit rate.
    #[allow(unsafe_code, reason = "hands a picture to the OpenH264 encoder and reads back the bytes it produced")]
    pub fn encode(
        &mut self,
        luma: &[u8],
        blue: &[u8],
        red: &[u8],
        when: u64,
    ) -> Result<Option<Encoded<'_>>, CodecError> {
        let (width, height) = (self.width as usize, self.height as usize);
        let chroma = (width / 2) * (height / 2);
        if luma.len() != width * height || blue.len() != chroma || red.len() != chroma {
            return Err(CodecError("the picture's planes do not match the encoder's size".into()));
        }
        let picture = SourcePicture {
            format: VIDEO_FORMAT_I420,
            stride: [width as c_int, (width / 2) as c_int, (width / 2) as c_int, 0],
            data: [luma.as_ptr(), blue.as_ptr(), red.as_ptr(), ptr::null()],
            width: width as c_int,
            height: height as c_int,
            timestamp: when as i64,
            psnr: [false; 3],
        };
        let output: *mut c_void = match &mut self.output {
            Output::Before26(info) => ptr::from_mut::<FrameInfo<LayerBefore26>>(info).cast(),
            Output::From26(info) => ptr::from_mut::<FrameInfo<LayerFrom26>>(info).cast(),
        };
        // SAFETY: `handle` is this live encoder. `EncodeFrame` reads the
        // planes through `picture`, whose strides and size were checked
        // against the slices' lengths above and which outlive the call, and
        // writes an `SFrameBSInfo` to `output`: that is the variant chosen
        // from the library's own version, so it is as large as what the
        // library writes.
        let result = unsafe { ((**self.handle).encode_frame)(self.handle, &picture, output) };
        if result != 0 {
            return Err(CodecError(format!("OpenH264 could not encode a frame ({result})")));
        }
        let frame_type = match &self.output {
            Output::Before26(info) => info.frame_type,
            Output::From26(info) => info.frame_type,
        };
        if frame_type == FRAME_SKIPPED || frame_type == FRAME_INVALID {
            return Ok(None);
        }
        self.frame.clear();
        let layers: Vec<LayerBefore26> = match &self.output {
            Output::Before26(info) => {
                info.layers.iter().take(info.layer_count.clamp(0, LAYERS as c_int) as usize).copied().collect()
            }
            Output::From26(info) => info
                .layers
                .iter()
                .take(info.layer_count.clamp(0, LAYERS as c_int) as usize)
                .map(|layer| layer.layer)
                .collect(),
        };
        for layer in layers {
            if layer.nal_count <= 0 || layer.nal_lengths.is_null() || layer.bytes.is_null() {
                continue;
            }
            // SAFETY: after a successful `EncodeFrame`, each layer counted
            // in `iLayerNum` has `iNalCount` lengths at `pNalLengthInByte`
            // and that many bytes in all at `pBsBuf`, both in buffers the
            // encoder owns and keeps until its next call. The bytes are
            // copied out before this method returns.
            unsafe {
                let lengths = std::slice::from_raw_parts(layer.nal_lengths, layer.nal_count as usize);
                let total: usize = lengths.iter().map(|length| (*length).max(0) as usize).sum();
                self.frame.extend_from_slice(std::slice::from_raw_parts(layer.bytes, total));
            }
        }
        if self.frame.is_empty() {
            return Ok(None);
        }
        Ok(Some(Encoded { bytes: &self.frame, key: frame_type == FRAME_IDR }))
    }
}

impl Drop for Encoder {
    #[allow(unsafe_code, reason = "an OpenH264 encoder is released through its C interface")]
    fn drop(&mut self) {
        // SAFETY: `handle` came from `WelsCreateSVCEncoder` of this library,
        // which `codec` keeps loaded, and is not used after this.
        unsafe {
            ((**self.handle).uninitialize)(self.handle);
            (self.codec.0.destroy_encoder)(self.handle);
        }
    }
}

/// A decoded picture in I420, borrowed from the decoder until its next call.
pub struct Decoded<'a> {
    pub width: u32,
    pub height: u32,
    pub luma: &'a [u8],
    pub luma_stride: usize,
    pub blue: &'a [u8],
    pub red: &'a [u8],
    pub chroma_stride: usize,
}

pub struct Decoder {
    handle: DecoderHandle,
    codec: Codec,
}

// SAFETY: as for `Encoder`: the decoder may move between threads and is
// only used through `&mut self`.
#[allow(unsafe_code, reason = "the decoder handle is a raw pointer but may move between threads")]
unsafe impl Send for Decoder {}

impl Decoder {
    #[allow(unsafe_code, reason = "creates and configures an OpenH264 decoder through its C interface")]
    pub fn new(codec: &Codec) -> Result<Decoder, CodecError> {
        let mut handle: DecoderHandle = ptr::null_mut();
        // SAFETY: `WelsCreateDecoder` writes a new decoder's handle to the
        // pointer it is given, or leaves it null and returns non-zero.
        let created = unsafe { (codec.0.create_decoder)(&mut handle) };
        if created != 0 || handle.is_null() {
            return Err(CodecError(format!("OpenH264 made no decoder ({created})")));
        }
        let decoder = Decoder { handle, codec: codec.clone() };
        let settings = DecoderSettings {
            file_name: ptr::null(),
            cpu_load: 0,
            target_layer: 0,
            concealment: CONCEAL_BY_COPYING,
            parse_only: false,
            property_size: std::mem::size_of::<(c_uint, c_int)>() as c_uint,
            bitstream: BITSTREAM_DEFAULT,
        };
        let mut quiet = LOG_QUIET;
        // SAFETY: `handle` is the live decoder just created. `SetOption`
        // with the trace level reads one int; `Initialize` reads the
        // `SDecodingParam` that `settings` mirrors. Neither keeps its
        // argument.
        let initialized = unsafe {
            let table = &**handle;
            (table.set_option)(handle, DECODER_OPTION_TRACE_LEVEL, ptr::from_mut(&mut quiet).cast());
            (table.initialize)(handle, &settings)
        };
        if initialized != 0 {
            return Err(CodecError(format!("OpenH264's decoder did not start ({initialized})")));
        }
        Ok(decoder)
    }

    /// Decodes one frame as the encoder gave it. None when the bytes held
    /// no picture; an error when they could not be decoded, after which the
    /// decoder needs a key frame.
    #[allow(unsafe_code, reason = "hands bytes to the OpenH264 decoder and borrows the picture it decoded")]
    pub fn decode(&mut self, bytes: &[u8]) -> Result<Option<Decoded<'_>>, CodecError> {
        let Ok(length) = c_int::try_from(bytes.len()) else { return Err(CodecError("the frame is too large".into())) };
        let mut planes: [*mut c_uchar; 3] = [ptr::null_mut(); 3];
        let mut info = BufferInfo {
            status: 0,
            in_timestamp: 0,
            out_timestamp: 0,
            width: 0,
            height: 0,
            format: 0,
            stride: [0; 2],
            planes: [ptr::null_mut(); 3],
        };
        // SAFETY: `handle` is this live decoder. `DecodeFrameNoDelay` reads
        // `length` bytes at `bytes`, writes three plane pointers to `planes`
        // and an `SBufferInfo` to `info`, which mirrors it.
        let state = unsafe {
            ((**self.handle).decode_frame_no_delay)(self.handle, bytes.as_ptr(), length, planes.as_mut_ptr(), &mut info)
        };
        if state != 0 {
            return Err(CodecError(format!("OpenH264 could not decode a frame ({state:#x})")));
        }
        if info.status != 1 {
            return Ok(None);
        }
        let (width, height) = (info.width, info.height);
        let (luma_stride, chroma_stride) = (info.stride[0], info.stride[1]);
        let sensible = width > 0
            && height > 0
            && width as u32 <= LARGEST.0
            && height as u32 <= LARGEST.1
            && luma_stride >= width
            && chroma_stride >= (width + 1) / 2
            && planes.iter().all(|plane| !plane.is_null());
        if !sensible {
            return Err(CodecError("OpenH264 gave a picture that makes no sense".into()));
        }
        let (width, height) = (width as usize, height as usize);
        let (luma_stride, chroma_stride) = (luma_stride as usize, chroma_stride as usize);
        let chroma_rows = height.div_ceil(2);
        // SAFETY: with status 1 the decoder has a picture of `iWidth` by
        // `iHeight` in its own buffers, kept until its next call: the luma
        // plane has `height` rows of `iStride[0]` bytes and each chroma
        // plane half as many rows of `iStride[1]`, of which the last row
        // may end after its `width` bytes. The slices stop there, and
        // borrow `self` so no call can replace the buffers while they live.
        let (luma, blue, red) = unsafe {
            (
                std::slice::from_raw_parts(planes[0], luma_stride * (height - 1) + width),
                std::slice::from_raw_parts(planes[1], chroma_stride * (chroma_rows - 1) + width.div_ceil(2)),
                std::slice::from_raw_parts(planes[2], chroma_stride * (chroma_rows - 1) + width.div_ceil(2)),
            )
        };
        Ok(Some(Decoded { width: width as u32, height: height as u32, luma, luma_stride, blue, red, chroma_stride }))
    }
}

impl Drop for Decoder {
    #[allow(unsafe_code, reason = "an OpenH264 decoder is released through its C interface")]
    fn drop(&mut self) {
        // SAFETY: `handle` came from `WelsCreateDecoder` of this library,
        // which `codec` keeps loaded, and is not used after this.
        unsafe {
            ((**self.handle).uninitialize)(self.handle);
            (self.codec.0.destroy_decoder)(self.handle);
        }
    }
}

/// The system's OpenH264 (or the file `TILECEPTION_OPENH264` names), for the
/// tests of this crate and of the compositor's use of it. Where it cannot be
/// loaded the test passes without testing anything, unless
/// `TILECEPTION_REQUIRE_OPENH264` is set to something but 0: then it fails,
/// so that CI cannot go green without testing the codec. Not for use outside
/// tests.
#[doc(hidden)]
pub fn test_codec() -> Option<Codec> {
    match Codec::load() {
        Ok(codec) => {
            eprintln!("testing with OpenH264 {}", codec.version());
            Some(codec)
        }
        Err(error) => {
            let required =
                std::env::var("TILECEPTION_REQUIRE_OPENH264").is_ok_and(|value| !value.is_empty() && value != "0");
            assert!(!required, "TILECEPTION_REQUIRE_OPENH264 is set but OpenH264 cannot be loaded: {error}");
            eprintln!("skipped: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn structures_are_as_large_as_a_c_compiler_makes_them() {
        // Printed by a C++ program including the headers of every release
        // from 2.3.0 to 2.7.0 (see the top of this file), on x86-64: the
        // sizes and offsets below are the same in 2.3.0 to 2.5.0 (except
        // where noted) and in 2.6.0 and 2.7.0. They only hold on 64-bit
        // machines.
        if size_of::<usize>() != 8 {
            return;
        }
        assert_eq!(size_of::<EncoderSettings>(), 24);
        assert_eq!(size_of::<SourcePicture>(), 80);
        assert_eq!((offset_of!(SourcePicture, data), offset_of!(SourcePicture, width)), (24, 56));
        assert_eq!(offset_of!(SourcePicture, timestamp), 64);
        // 2.3.0 to 2.5.0 have 72 bytes: everything before the PSNR flags,
        // which they never read.
        assert_eq!(offset_of!(SourcePicture, psnr), 72);
        assert_eq!(size_of::<LayerBefore26>(), 40);
        assert_eq!((offset_of!(LayerBefore26, frame_type), offset_of!(LayerBefore26, layer_type)), (4, 8));
        assert_eq!((offset_of!(LayerBefore26, nal_count), offset_of!(LayerBefore26, nal_lengths)), (16, 24));
        assert_eq!(offset_of!(LayerBefore26, bytes), 32);
        assert_eq!(size_of::<LayerFrom26>(), 56);
        assert_eq!(size_of::<FrameInfo<LayerBefore26>>(), 5144);
        assert_eq!(offset_of!(FrameInfo<LayerBefore26>, layers), 8);
        assert_eq!(offset_of!(FrameInfo<LayerBefore26>, frame_type), 5128);
        assert_eq!(size_of::<FrameInfo<LayerFrom26>>(), 7192);
        assert_eq!(offset_of!(FrameInfo<LayerFrom26>, frame_type), 7176);
        assert_eq!(size_of::<BufferInfo>(), 72);
        assert_eq!((offset_of!(BufferInfo, width), offset_of!(BufferInfo, planes)), (24, 48));
        assert_eq!(size_of::<DecoderSettings>(), 32);
        assert_eq!((offset_of!(DecoderSettings, concealment), offset_of!(DecoderSettings, parse_only)), (16, 20));
        assert_eq!(offset_of!(DecoderSettings, property_size), 24);
    }

    #[test]
    fn only_checked_versions_get_a_shape() {
        // Debian 12 has 2.3, Ubuntu 24.04 has 2.4, Debian 13 has 2.6.
        assert_eq!(shape(2, 3), Some(Shape::Before26));
        assert_eq!(shape(2, 4), Some(Shape::Before26));
        assert_eq!(shape(2, 5), Some(Shape::Before26));
        assert_eq!(shape(2, 6), Some(Shape::From26));
        assert_eq!(shape(2, 7), Some(Shape::From26));
        assert_eq!(shape(2, 2), None);
        assert_eq!(shape(2, 8), None);
        assert_eq!(shape(3, 0), None);
    }

    #[test]
    fn sizes_that_can_be_encoded() {
        assert!(encodable(1280, 720));
        assert!(encodable(854, 480));
        assert!(!encodable(853, 480));
        assert!(!encodable(8, 8));
        assert!(!encodable(4098, 1080));
    }

    #[test]
    fn a_missing_library_is_reported_not_fatal() {
        let missing = Codec::load_from(&[PathBuf::from("/nonexistent/libopenh264.so")]);
        assert!(matches!(missing, Err(LoadError::Missing(_))));
        // A library that is not OpenH264.
        let other = Codec::load_from(&[PathBuf::from("libc.so.6")]);
        assert!(matches!(other, Err(LoadError::Incomplete(_))));
    }

    /// A grey picture with a stripe at `step`: the planes of an I420 frame.
    fn planes(width: usize, height: usize, step: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut luma = vec![100u8; width * height];
        for line in 0..height {
            for column in 0..width {
                if (column + step * 9) % 40 < 8 {
                    luma[line * width + column] = 200;
                }
            }
        }
        (luma, vec![128u8; width * height / 4], vec![128u8; width * height / 4])
    }

    /// Whether Annex B `bytes` hold a slice of an IDR picture (NAL type 5).
    fn has_idr_slice(bytes: &[u8]) -> bool {
        bytes.windows(4).any(|window| window[..3] == [0, 0, 1] && window[3] & 0x1f == 5)
    }

    #[test]
    fn a_forced_key_frame_is_an_idr_frame_every_time() {
        let Some(codec) = test_codec() else { return };
        let (width, height) = (320, 240);
        let mut encoder = Encoder::new(&codec, width as u32, height as u32, 1_000_000, 30.0).expect("an encoder");
        let mut key_frames = 0;
        for step in 0..60 {
            let (luma, blue, red) = planes(width, height, step);
            // Several times, and between frames that are not: the layer
            // argument must be what the library expects every time.
            let forced = step % 20 == 10;
            if forced {
                assert!(encoder.force_key(), "OpenH264 refused to force a key frame");
            }
            let encoded = encoder.encode(&luma, &blue, &red, step as u64 * 33).expect("encodes");
            let Some(encoded) = encoded else {
                assert!(!forced, "a forced key frame was skipped");
                continue;
            };
            // The key flag is what the library says; the bytes must agree.
            assert_eq!(encoded.key, has_idr_slice(encoded.bytes), "step {step}");
            assert_eq!(encoded.key, step == 0 || forced, "step {step}: key frame or not");
            key_frames += usize::from(encoded.key);
            // A key frame stands alone: a new decoder takes it.
            if encoded.key {
                let mut decoder = Decoder::new(&codec).expect("a decoder");
                let decoded = decoder.decode(encoded.bytes).expect("decodes").expect("a picture");
                assert_eq!((decoded.width, decoded.height), (width as u32, height as u32));
            }
        }
        assert_eq!(key_frames, 4, "the first frame and three forced ones");
    }
}
