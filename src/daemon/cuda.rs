//! O pedaco do CUDA que o clipr usa, carregado de `libcuda.so.1` em tempo de
//! execucao: registrar texturas do OpenGL e copia-las para os quadros do
//! encoder (que o FFmpeg aloca na memoria da GPU).

use libloading::Library;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};

pub type CuResult = c_int;
pub type CuContext = *mut c_void;
pub type CuGraphicsResource = *mut c_void;
pub type CuArray = *mut c_void;
pub type CuStream = *mut c_void;
pub type CuDevicePtr = u64;

const CU_MEMORYTYPE_DEVICE: c_uint = 2;
const CU_MEMORYTYPE_ARRAY: c_uint = 3;
const CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY: c_uint = 1;

#[repr(C)]
struct Memcpy2D {
    src_x_in_bytes: usize,
    src_y: usize,
    src_memory_type: c_uint,
    src_host: *const c_void,
    src_device: CuDevicePtr,
    src_array: CuArray,
    src_pitch: usize,
    dst_x_in_bytes: usize,
    dst_y: usize,
    dst_memory_type: c_uint,
    dst_host: *mut c_void,
    dst_device: CuDevicePtr,
    dst_array: CuArray,
    dst_pitch: usize,
    width_in_bytes: usize,
    height: usize,
}

type FnCtxPush = unsafe extern "C" fn(CuContext) -> CuResult;
type FnCtxPop = unsafe extern "C" fn(*mut CuContext) -> CuResult;
type FnRegisterImage =
    unsafe extern "C" fn(*mut CuGraphicsResource, c_uint, c_uint, c_uint) -> CuResult;
type FnUnregister = unsafe extern "C" fn(CuGraphicsResource) -> CuResult;
type FnMap = unsafe extern "C" fn(c_uint, *mut CuGraphicsResource, CuStream) -> CuResult;
type FnGetArray =
    unsafe extern "C" fn(*mut CuArray, CuGraphicsResource, c_uint, c_uint) -> CuResult;
type FnMemcpy2D = unsafe extern "C" fn(*const Memcpy2D) -> CuResult;
type FnErrorString = unsafe extern "C" fn(CuResult, *mut *const c_char) -> CuResult;

pub struct Cuda {
    _lib: Library,
    ctx_push: FnCtxPush,
    ctx_pop: FnCtxPop,
    register_image: FnRegisterImage,
    unregister: FnUnregister,
    map: FnMap,
    unmap: FnMap,
    get_array: FnGetArray,
    memcpy_2d: FnMemcpy2D,
    error_string: FnErrorString,
}

macro_rules! sym {
    ($lib:expr, $name:literal) => {
        // SAFETY: o tipo declarado bate com a assinatura da API do CUDA.
        *unsafe { $lib.get(concat!($name, "\0").as_bytes()) }
            .map_err(|e| format!("libcuda: {}: {e}", $name))?
    };
}

impl Cuda {
    pub fn load() -> Result<Self, String> {
        // SAFETY: carregar a libcuda roda so os construtores dela.
        let lib = unsafe { Library::new("libcuda.so.1") }
            .map_err(|e| format!("libcuda not found (NVIDIA driver): {e}"))?;
        Ok(Self {
            ctx_push: sym!(lib, "cuCtxPushCurrent_v2"),
            ctx_pop: sym!(lib, "cuCtxPopCurrent_v2"),
            register_image: sym!(lib, "cuGraphicsGLRegisterImage"),
            unregister: sym!(lib, "cuGraphicsUnregisterResource"),
            map: sym!(lib, "cuGraphicsMapResources"),
            unmap: sym!(lib, "cuGraphicsUnmapResources"),
            get_array: sym!(lib, "cuGraphicsSubResourceGetMappedArray"),
            memcpy_2d: sym!(lib, "cuMemcpy2D_v2"),
            error_string: sym!(lib, "cuGetErrorString"),
            _lib: lib,
        })
    }

    fn check(&self, r: CuResult, what: &str) -> Result<(), String> {
        if r == 0 {
            return Ok(());
        }
        let mut s: *const c_char = std::ptr::null();
        // SAFETY: cuGetErrorString devolve uma string estatica ou nada.
        unsafe { (self.error_string)(r, &mut s) };
        let msg = if s.is_null() {
            format!("error {r}")
        } else {
            // SAFETY: string terminada em NUL do proprio CUDA.
            unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
        };
        Err(format!("{what}: {msg}"))
    }

    /// Roda `f` com o contexto CUDA ativo nesta thread.
    pub fn with_ctx<R>(
        &self,
        ctx: CuContext,
        f: impl FnOnce() -> Result<R, String>,
    ) -> Result<R, String> {
        // SAFETY: ctx vem do FFmpeg e vive enquanto o encoder viver.
        self.check(unsafe { (self.ctx_push)(ctx) }, "cuCtxPushCurrent")?;
        let r = f();
        let mut old: CuContext = std::ptr::null_mut();
        // SAFETY: desfaz o push acima.
        unsafe { (self.ctx_pop)(&mut old) };
        r
    }

    /// Registra uma textura 2D do OpenGL (precisa do contexto GL ativo).
    pub fn register_texture(&self, texture: u32) -> Result<CuGraphicsResource, String> {
        let mut res: CuGraphicsResource = std::ptr::null_mut();
        // SAFETY: textura valida no contexto GL atual; GL_TEXTURE_2D = 0x0DE1.
        let r = unsafe {
            (self.register_image)(
                &mut res,
                texture,
                0x0DE1,
                CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY,
            )
        };
        self.check(r, "cuGraphicsGLRegisterImage")?;
        Ok(res)
    }

    pub fn unregister(&self, res: CuGraphicsResource) {
        // SAFETY: res veio de register_texture.
        unsafe { (self.unregister)(res) };
    }

    /// Copia as texturas registradas (uma por plano) para a memoria da GPU
    /// em `planes`: (ponteiro, pitch, largura em bytes, altura).
    pub fn copy_textures(
        &self,
        resources: &mut [CuGraphicsResource],
        planes: &[(CuDevicePtr, usize, usize, usize)],
    ) -> Result<(), String> {
        let n = resources.len() as c_uint;
        // SAFETY: os recursos foram registrados e o contexto esta ativo.
        self.check(
            unsafe { (self.map)(n, resources.as_mut_ptr(), std::ptr::null_mut()) },
            "cuGraphicsMapResources",
        )?;
        let result = (|| {
            for (res, &(dst, pitch, width, height)) in resources.iter().zip(planes) {
                let mut array: CuArray = std::ptr::null_mut();
                // SAFETY: recurso mapeado acima.
                self.check(
                    unsafe { (self.get_array)(&mut array, *res, 0, 0) },
                    "cuGraphicsSubResourceGetMappedArray",
                )?;
                let copy = Memcpy2D {
                    src_x_in_bytes: 0,
                    src_y: 0,
                    src_memory_type: CU_MEMORYTYPE_ARRAY,
                    src_host: std::ptr::null(),
                    src_device: 0,
                    src_array: array,
                    src_pitch: 0,
                    dst_x_in_bytes: 0,
                    dst_y: 0,
                    dst_memory_type: CU_MEMORYTYPE_DEVICE,
                    dst_host: std::ptr::null_mut(),
                    dst_device: dst,
                    dst_array: std::ptr::null_mut(),
                    dst_pitch: pitch,
                    width_in_bytes: width,
                    height,
                };
                // SAFETY: origem e destino tem pelo menos width x height.
                self.check(unsafe { (self.memcpy_2d)(&copy) }, "cuMemcpy2D")?;
            }
            Ok(())
        })();
        // SAFETY: desfaz o map acima.
        unsafe { (self.unmap)(n, resources.as_mut_ptr(), std::ptr::null_mut()) };
        result
    }
}
