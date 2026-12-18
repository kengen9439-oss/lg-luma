//! TV-only FreeType glyph rasterization (B2).
//!
//! The webOS Chromium renderer rasterizes text through FreeType; Luma's vector outlines
//! with multisample coverage look softer at 1080p. This loads the TV's own
//! `libfreetype.so.6` (2.9.1 on webOS 6) through dlopen and rasterizes hinted grayscale
//! coverage bitmaps that the renderer uploads to a texture atlas. Any failure returns
//! `None` so the existing vector text path stays as a fallback.
use std::{
    ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_ushort, c_void},
    sync::OnceLock,
};

const FT_LOAD_NO_HINTING: i32 = 1 << 1;
const FT_LOAD_NO_BITMAP: i32 = 1 << 3;
const FT_LOAD_FORCE_AUTOHINT: i32 = 1 << 5;
const FT_LOAD_TARGET_LIGHT: i32 = 1 << 16;
const FT_GLYPH_FORMAT_OUTLINE: c_int = 0x6f75_746c;
const FT_PIXEL_MODE_GRAY: u8 = 2;
const FT_RENDER_MODE_NORMAL: c_uint = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintMode {
    Light,
    Normal,
    Auto,
    None,
}

impl HintMode {
    fn load_flags(self) -> i32 {
        match self {
            Self::Light => FT_LOAD_NO_BITMAP | FT_LOAD_TARGET_LIGHT,
            Self::Normal => FT_LOAD_NO_BITMAP,
            Self::Auto => FT_LOAD_NO_BITMAP | FT_LOAD_FORCE_AUTOHINT,
            Self::None => FT_LOAD_NO_BITMAP | FT_LOAD_NO_HINTING,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Normal => "normal",
            Self::Auto => "auto",
            Self::None => "none",
        }
    }
}

fn hint_mode() -> HintMode {
    match std::env::var("LUMA_FT_HINT").as_deref() {
        Ok("normal") => HintMode::Normal,
        Ok("auto") | Ok("normalauto") => HintMode::Auto,
        Ok("lightauto") => HintMode::Light,
        Ok("none") => HintMode::None,
        _ => HintMode::Light,
    }
}

#[repr(C)]
struct FtVector {
    x: c_long,
    y: c_long,
}

#[repr(C)]
struct FtBBox {
    x_min: c_long,
    y_min: c_long,
    x_max: c_long,
    y_max: c_long,
}

#[repr(C)]
struct FtGeneric {
    data: *mut c_void,
    finalizer: *mut c_void,
}

#[repr(C)]
struct FtGlyphMetrics {
    width: c_long,
    height: c_long,
    hori_bearing_x: c_long,
    hori_bearing_y: c_long,
    hori_advance: c_long,
    vert_bearing_x: c_long,
    vert_bearing_y: c_long,
    vert_advance: c_long,
}

#[repr(C)]
struct FtBitmap {
    rows: c_uint,
    width: c_uint,
    pitch: c_int,
    buffer: *mut u8,
    num_grays: c_ushort,
    pixel_mode: u8,
    palette_mode: u8,
    palette: *mut c_void,
}

#[repr(C)]
struct FtOutline {
    n_contours: c_short,
    n_points: c_short,
    points: *mut FtVector,
    tags: *mut u8,
    contours: *mut c_short,
    flags: c_int,
}

#[repr(C)]
struct FtGlyphSlotRec {
    library: *mut c_void,
    face: *mut FtFaceRec,
    next: *mut FtGlyphSlotRec,
    reserved: c_uint,
    generic: FtGeneric,
    metrics: FtGlyphMetrics,
    linear_hori_advance: c_long,
    linear_vert_advance: c_long,
    advance: FtVector,
    format: c_int,
    bitmap: FtBitmap,
    bitmap_left: c_int,
    bitmap_top: c_int,
    outline: FtOutline,
}

#[repr(C)]
struct FtFaceRec {
    num_faces: c_long,
    face_index: c_long,
    face_flags: c_long,
    style_flags: c_long,
    num_glyphs: c_long,
    family_name: *mut c_char,
    style_name: *mut c_char,
    num_fixed_sizes: c_int,
    available_sizes: *mut c_void,
    num_charmaps: c_int,
    charmaps: *mut c_void,
    generic: FtGeneric,
    bbox: FtBBox,
    units_per_em: c_ushort,
    ascender: c_short,
    descender: c_short,
    height: c_short,
    max_advance_width: c_short,
    max_advance_height: c_short,
    underline_position: c_short,
    underline_thickness: c_short,
    glyph: *mut FtGlyphSlotRec,
    size: *mut c_void,
    charmap: *mut c_void,
}

type FtInit = unsafe extern "C" fn(*mut *mut c_void) -> c_int;
type FtNewMemoryFace =
    unsafe extern "C" fn(*mut c_void, *const u8, c_long, c_long, *mut *mut FtFaceRec) -> c_int;
type FtDoneFace = unsafe extern "C" fn(*mut FtFaceRec) -> c_int;
type FtGetCharIndex = unsafe extern "C" fn(*mut FtFaceRec, c_ulong) -> c_uint;
type FtSetPixelSizes = unsafe extern "C" fn(*mut FtFaceRec, c_uint, c_uint) -> c_int;
type FtLoadGlyph = unsafe extern "C" fn(*mut FtFaceRec, c_uint, i32) -> c_int;
type FtRenderGlyph = unsafe extern "C" fn(*mut FtGlyphSlotRec, c_uint) -> c_int;
type FtLibraryVersion = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int, *mut c_int);

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

struct Library {
    raw: *mut c_void,
    new_memory_face: FtNewMemoryFace,
    done_face: FtDoneFace,
    get_char_index: FtGetCharIndex,
    set_pixel_sizes: FtSetPixelSizes,
    load_glyph: FtLoadGlyph,
    render_glyph: FtRenderGlyph,
    hint: HintMode,
}

// The FreeType library handle and entry points are immutable after initialization; the
// renderer only uses them from its single UI thread.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();

fn library() -> Option<&'static Library> {
    LIBRARY
        .get_or_init(|| {
            const RTLD_LAZY: c_int = 0x1;
            // SAFETY: a NUL-terminated soname and a valid lazy dlopen flag.
            let handle = unsafe { dlopen(c"libfreetype.so.6".as_ptr(), RTLD_LAZY) };
            if handle.is_null() {
                return None;
            }
            let symbol = |name: &std::ffi::CStr| {
                // SAFETY: a loaded library handle and a NUL-terminated symbol name.
                let address = unsafe { dlsym(handle, name.as_ptr()) };
                (!address.is_null()).then_some(address)
            };
            // SAFETY: all entry points are FreeType 2.9.1 C functions from libfreetype.so.6.
            unsafe {
                let init: FtInit = std::mem::transmute(symbol(c"FT_Init_FreeType")?);
                let new_memory_face: FtNewMemoryFace =
                    std::mem::transmute(symbol(c"FT_New_Memory_Face")?);
                let done_face: FtDoneFace = std::mem::transmute(symbol(c"FT_Done_Face")?);
                let get_char_index: FtGetCharIndex =
                    std::mem::transmute(symbol(c"FT_Get_Char_Index")?);
                let set_pixel_sizes: FtSetPixelSizes =
                    std::mem::transmute(symbol(c"FT_Set_Pixel_Sizes")?);
                let load_glyph: FtLoadGlyph = std::mem::transmute(symbol(c"FT_Load_Glyph")?);
                let render_glyph: FtRenderGlyph =
                    std::mem::transmute(symbol(c"FT_Render_Glyph")?);
                let mut raw = std::ptr::null_mut();
                if init(&mut raw) != 0 || raw.is_null() {
                    return None;
                }
                let mut major = 0;
                let mut minor = 0;
                let mut patch = 0;
                if let Some(version) = symbol(c"FT_Library_Version") {
                    let version: FtLibraryVersion = std::mem::transmute(version);
                    version(raw, &mut major, &mut minor, &mut patch);
                }
                let hint = hint_mode();
                eprintln!(
                    "Luma freetype: {}.{}.{} loaded, hint {}",
                    major,
                    minor,
                    patch,
                    hint.label()
                );
                Some(Library {
                    raw,
                    new_memory_face,
                    done_face,
                    get_char_index,
                    set_pixel_sizes,
                    load_glyph,
                    render_glyph,
                    hint,
                })
            }
        })
        .as_ref()
}

pub fn available() -> bool {
    library().is_some()
}

pub struct RasterGlyph {
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub coverage: Vec<u8>,
}

pub struct FtFace {
    face: *mut FtFaceRec,
    // FreeType reads the face from this memory for its whole lifetime.
    _bytes: Box<[u8]>,
    hint: HintMode,
    last_size: u32,
}

impl FtFace {
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        let library = library()?;
        let bytes = bytes.into_boxed_slice();
        let mut face = std::ptr::null_mut();
        // SAFETY: the bytes outlive the face (stored in Self); face index 0 is valid.
        let error = unsafe {
            (library.new_memory_face)(
                library.raw,
                bytes.as_ptr(),
                bytes.len() as c_long,
                0,
                &mut face,
            )
        };
        if error != 0 || face.is_null() {
            return None;
        }
        Some(Self {
            face,
            _bytes: bytes,
            hint: library.hint,
            last_size: 0,
        })
    }

    pub fn rasterize(&mut self, character: char, size_px: u32) -> Option<RasterGlyph> {
        let library = library()?;
        if size_px == 0 || size_px > u16::MAX as u32 {
            return None;
        }
        // SAFETY: face is a valid FT_Face for this FtFace.
        let glyph_index = unsafe { (library.get_char_index)(self.face, character as c_ulong) };
        if glyph_index == 0 {
            return None;
        }
        if self.last_size != size_px {
            // SAFETY: face is valid; 0 width means square pixel size.
            let error = unsafe { (library.set_pixel_sizes)(self.face, 0, size_px) };
            if error != 0 {
                return None;
            }
            self.last_size = size_px;
        }
        // SAFETY: face and glyph index are valid.
        let error =
            unsafe { (library.load_glyph)(self.face, glyph_index, self.hint.load_flags()) };
        if error != 0 {
            return None;
        }
        // SAFETY: FreeType owns the glyph slot pointed to by face->glyph.
        let slot = unsafe { (*self.face).glyph };
        if slot.is_null() {
            return None;
        }
        // SAFETY: slot belongs to face; check the loaded glyph is an outline before rendering.
        let format = unsafe { (*slot).format };
        if format != FT_GLYPH_FORMAT_OUTLINE {
            return None;
        }
        // SAFETY: slot is a valid outline glyph slot.
        let error = unsafe { (library.render_glyph)(slot, FT_RENDER_MODE_NORMAL) };
        if error != 0 {
            return None;
        }
        // SAFETY: after rendering, the slot holds the coverage bitmap and integer offsets.
        let (width, height, left, top, pixel_mode, pitch, buffer) = unsafe {
            let slot = &*slot;
            (
                slot.bitmap.width,
                slot.bitmap.rows,
                slot.bitmap_left,
                slot.bitmap_top,
                slot.bitmap.pixel_mode,
                slot.bitmap.pitch,
                slot.bitmap.buffer,
            )
        };
        if width == 0 || height == 0 {
            return Some(RasterGlyph {
                width: 0,
                height: 0,
                left: 0,
                top: 0,
                coverage: Vec::new(),
            });
        }
        if pixel_mode != FT_PIXEL_MODE_GRAY || buffer.is_null() {
            return None;
        }
        let stride = pitch.unsigned_abs() as usize;
        let width_usize = width as usize;
        if stride < width_usize {
            return None;
        }
        let mut coverage = Vec::with_capacity(width_usize * height as usize);
        // SAFETY: FreeType guarantees rows * pitch bytes at buffer for a gray bitmap.
        unsafe {
            for row in 0..height as usize {
                // FreeType defines pitch as the signed byte step to the next row.
                let row_start = buffer.offset(row as isize * pitch as isize);
                coverage.extend_from_slice(std::slice::from_raw_parts(
                    row_start as *const u8,
                    width_usize,
                ));
            }
        }
        if size_px <= 40 {
            for alpha in &mut coverage {
                *alpha = crate::text_rendering::edge_contrast(*alpha);
            }
        }
        Some(RasterGlyph {
            width,
            height,
            left,
            top,
            coverage,
        })
    }
}

impl Drop for FtFace {
    fn drop(&mut self) {
        if let Some(library) = library() {
            // SAFETY: face was created by this library and is dropped once.
            unsafe {
                (library.done_face)(self.face);
            }
        }
    }
}
