//! OpenGL sem janela (EGL) para receber a imagem da tela e converte-la.
//!
//! Cada quadro que chega do GNOME (um dmabuf na memoria da GPU, ou memoria
//! comum como reserva) e copiado para `rgb`. Dali dois shaders geram os planos
//! Y e UV do NV12 (BT.709, faixa limitada), que o CUDA copia para o encoder.
//! O `rgb` tambem serve para o print.

use glow::HasContext;
use khronos_egl as egl;
use std::ffi::c_void;

type Egl = egl::DynamicInstance<egl::EGL1_5>;

const EGL_PLATFORM_DEVICE_EXT: egl::Enum = 0x313F;
const EGL_DRM_DEVICE_FILE_EXT: egl::Int = 0x3233;
const EGL_LINUX_DMA_BUF_EXT: egl::Enum = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: usize = 0x3271;
const EGL_NO_CONFIG_KHR: *mut c_void = std::ptr::null_mut();
const EGL_CONTEXT_OPENGL_PROFILE_MASK: usize = 0x30FD;
const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: usize = 0x1;

/// (fd, offset, pitch, modifier_lo, modifier_hi) de cada plano.
const PLANE_ATTRS: [[usize; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];

pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}

type QueryDevices = unsafe extern "C" fn(egl::Int, *mut *mut c_void, *mut egl::Int) -> egl::Boolean;
type QueryDeviceString = unsafe extern "C" fn(*mut c_void, egl::Int) -> *const i8;
type QueryModifiers = unsafe extern "C" fn(
    *mut c_void,
    egl::Int,
    egl::Int,
    *mut u64,
    *mut egl::Boolean,
    *mut egl::Int,
) -> egl::Boolean;
type ImageTargetTexture = unsafe extern "C" fn(u32, *mut c_void);

/// Um plano do dmabuf recebido.
pub struct DmabufPlane {
    pub fd: i32,
    pub offset: u32,
    pub stride: u32,
}

pub struct Gpu {
    egl: Egl,
    display: egl::Display,
    context: egl::Context,
    pub gl: glow::Context,
    image_target_texture: ImageTargetTexture,
    query_modifiers: Option<QueryModifiers>,
    pub drm_device: Option<String>,

    vao: glow::VertexArray,
    fbo: glow::Framebuffer,
    copy_prog: glow::Program,
    y_prog: glow::Program,
    uv_prog: glow::Program,
    import_tex: glow::Texture,

    pub width: i32,
    pub height: i32,
    /// Tamanho do video (par, como o NV12 exige).
    pub enc_width: i32,
    pub enc_height: i32,
    pub rgb: glow::Texture,
    pub y: glow::Texture,
    pub uv: glow::Texture,
    /// Ja chegou algum quadro?
    pub has_frame: bool,
}

const VERTEX: &str = r#"#version 330 core
out vec2 uv;
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    uv = p;
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const COPY_FRAG: &str = r#"#version 330 core
uniform sampler2D tex;
in vec2 uv;
out vec4 color;
void main() { color = vec4(texture(tex, uv).rgb, 1.0); }
"#;

const Y_FRAG: &str = r#"#version 330 core
uniform sampler2D tex;
in vec2 uv;
out float y;
void main() {
    vec3 c = texture(tex, uv).rgb;
    y = 16.0 / 255.0 + dot(c, vec3(0.1826, 0.6142, 0.0620));
}
"#;

const UV_FRAG: &str = r#"#version 330 core
uniform sampler2D tex;
in vec2 uv;
out vec2 cbcr;
void main() {
    vec3 c = texture(tex, uv).rgb;
    cbcr = vec2(
        128.0 / 255.0 + dot(c, vec3(-0.1006, -0.3386, 0.4392)),
        128.0 / 255.0 + dot(c, vec3(0.4392, -0.3989, -0.0403))
    );
}
"#;

impl Gpu {
    pub fn new() -> Result<Self, String> {
        // SAFETY: carrega a libEGL do sistema (glvnd).
        let egl = unsafe { Egl::load_required_from_filename("libEGL.so.1") }
            .map_err(|e| format!("couldn't load libEGL: {e}"))?;
        let proc = |name: &str| egl.get_proc_address(name).map(|f| f as *const c_void);

        let query_devices: QueryDevices = unsafe {
            std::mem::transmute(proc("eglQueryDevicesEXT").ok_or("EGL without eglQueryDevicesEXT")?)
        };
        let query_device_string: Option<QueryDeviceString> =
            proc("eglQueryDeviceStringEXT").map(|f| unsafe { std::mem::transmute(f) });

        // Escolhe a primeira GPU que tem um no de DRM (a que desenha a tela).
        let mut devices = [std::ptr::null_mut::<c_void>(); 16];
        let mut n: egl::Int = 0;
        // SAFETY: buffer com 16 posicoes.
        unsafe { query_devices(16, devices.as_mut_ptr(), &mut n) };
        let mut chosen = None;
        for &dev in devices.iter().take(n.max(0) as usize) {
            let file = query_device_string.and_then(|q| {
                // SAFETY: dev veio do proprio EGL.
                let s = unsafe { q(dev, EGL_DRM_DEVICE_FILE_EXT) };
                (!s.is_null()).then(|| {
                    // SAFETY: string terminada em NUL do EGL.
                    unsafe { std::ffi::CStr::from_ptr(s) }
                        .to_string_lossy()
                        .into_owned()
                })
            });
            if file.is_some() {
                chosen = Some((dev, file));
                break;
            }
        }
        let (device, drm_device) = chosen.ok_or("no GPU with EGL found")?;

        // SAFETY: dispositivo EGL valido; lista de atributos vazia.
        let display = unsafe {
            egl.get_platform_display(EGL_PLATFORM_DEVICE_EXT, device, &[egl::ATTRIB_NONE])
        }
        .map_err(|e| format!("eglGetPlatformDisplay: {e}"))?;
        egl.initialize(display)
            .map_err(|e| format!("eglInitialize: {e}"))?;
        egl.bind_api(egl::OPENGL_API)
            .map_err(|e| format!("eglBindAPI: {e}"))?;

        let ctx_attrs = [
            egl::CONTEXT_MAJOR_VERSION,
            3,
            egl::CONTEXT_MINOR_VERSION,
            3,
            EGL_CONTEXT_OPENGL_PROFILE_MASK as egl::Int,
            EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT as egl::Int,
            egl::NONE,
        ];
        // SAFETY: EGL_KHR_no_config_context (suportado pelo driver da NVIDIA).
        let no_config = unsafe { egl::Config::from_ptr(EGL_NO_CONFIG_KHR) };
        let context = egl
            .create_context(display, no_config, None, &ctx_attrs)
            .map_err(|e| format!("eglCreateContext: {e}"))?;
        egl.make_current(display, None, None, Some(context))
            .map_err(|e| format!("eglMakeCurrent: {e}"))?;

        // SAFETY: o contexto acima esta ativo nesta thread.
        let gl = unsafe {
            glow::Context::from_loader_function(|s| {
                egl.get_proc_address(s)
                    .map(|f| f as *const c_void)
                    .unwrap_or(std::ptr::null())
            })
        };
        let image_target_texture: ImageTargetTexture = unsafe {
            std::mem::transmute(
                proc("glEGLImageTargetTexture2DOES").ok_or("no glEGLImageTargetTexture2DOES")?,
            )
        };
        let query_modifiers: Option<QueryModifiers> =
            proc("eglQueryDmaBufModifiersEXT").map(|f| unsafe { std::mem::transmute(f) });

        // SAFETY: chamadas de GL com o contexto ativo.
        unsafe {
            let vao = gl.create_vertex_array()?;
            let fbo = gl.create_framebuffer()?;
            let copy_prog = program(&gl, COPY_FRAG)?;
            let y_prog = program(&gl, Y_FRAG)?;
            let uv_prog = program(&gl, UV_FRAG)?;
            let import_tex = gl.create_texture()?;
            let rgb = gl.create_texture()?;
            let y = gl.create_texture()?;
            let uv = gl.create_texture()?;
            for t in [import_tex, rgb, y, uv] {
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::LINEAR as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    glow::LINEAR as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_WRAP_S,
                    glow::CLAMP_TO_EDGE as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_WRAP_T,
                    glow::CLAMP_TO_EDGE as i32,
                );
            }
            Ok(Self {
                egl,
                display,
                context,
                gl,
                image_target_texture,
                query_modifiers,
                drm_device,
                vao,
                fbo,
                copy_prog,
                y_prog,
                uv_prog,
                import_tex,
                width: 0,
                height: 0,
                enc_width: 0,
                enc_height: 0,
                rgb,
                y,
                uv,
                has_frame: false,
            })
        }
    }

    /// Modificadores de dmabuf que a GPU consegue importar para `fourcc`.
    pub fn modifiers(&self, fourcc: u32) -> Vec<u64> {
        let Some(q) = self.query_modifiers else {
            return Vec::new();
        };
        let mut n: egl::Int = 0;
        let d = self.display.as_ptr();
        // SAFETY: primeiro so pergunta a quantidade, depois enche o vetor.
        unsafe {
            if q(
                d,
                fourcc as egl::Int,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut n,
            ) == 0
            {
                return Vec::new();
            }
            let mut mods = vec![0u64; n.max(0) as usize];
            let mut external = vec![0 as egl::Boolean; mods.len()];
            if q(
                d,
                fourcc as egl::Int,
                n,
                mods.as_mut_ptr(),
                external.as_mut_ptr(),
                &mut n,
            ) == 0
            {
                return Vec::new();
            }
            mods.truncate(n.max(0) as usize);
            // Os "external only" so servem para GL_TEXTURE_EXTERNAL_OES.
            mods.into_iter()
                .zip(external)
                .filter(|(_, ext)| *ext == 0)
                .map(|(m, _)| m)
                .collect()
        }
    }

    /// Cria as texturas do tamanho da tela.
    pub fn resize(&mut self, width: i32, height: i32) {
        self.width = width;
        self.height = height;
        self.enc_width = width & !1;
        self.enc_height = height & !1;
        let gl = &self.gl;
        // SAFETY: contexto ativo; texturas criadas em new().
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.rgb));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width,
                height,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, Some(self.y));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::R8 as i32,
                self.enc_width,
                self.enc_height,
                0,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, Some(self.uv));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RG8 as i32,
                self.enc_width / 2,
                self.enc_height / 2,
                0,
                glow::RG,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
        }
        self.has_frame = false;
    }

    /// Importa um dmabuf da tela e converte.
    pub fn import_dmabuf(
        &mut self,
        fourcc: u32,
        modifier: Option<u64>,
        planes: &[DmabufPlane],
    ) -> Result<(), String> {
        let mut attrs: Vec<usize> = vec![
            egl::WIDTH as usize,
            self.width as usize,
            egl::HEIGHT as usize,
            self.height as usize,
            EGL_LINUX_DRM_FOURCC_EXT,
            fourcc as usize,
        ];
        for (p, a) in planes.iter().zip(PLANE_ATTRS) {
            attrs.extend_from_slice(&[
                a[0],
                p.fd as usize,
                a[1],
                p.offset as usize,
                a[2],
                p.stride as usize,
            ]);
            if let Some(m) = modifier.filter(|m| *m != DRM_FORMAT_MOD_INVALID) {
                attrs.extend_from_slice(&[
                    a[3],
                    (m & 0xffff_ffff) as usize,
                    a[4],
                    (m >> 32) as usize,
                ]);
            }
        }
        attrs.push(egl::ATTRIB_NONE);
        // SAFETY: EGL_NO_CONTEXT e buffer nulo, como pede EGL_LINUX_DMA_BUF_EXT.
        let image = self
            .egl
            .create_image(
                self.display,
                unsafe { egl::Context::from_ptr(std::ptr::null_mut()) },
                EGL_LINUX_DMA_BUF_EXT,
                unsafe { egl::ClientBuffer::from_ptr(std::ptr::null_mut()) },
                &attrs,
            )
            .map_err(|e| format!("eglCreateImage (dmabuf): {e}"))?;
        // SAFETY: contexto ativo; a imagem vale ate o destroy logo abaixo.
        unsafe {
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(self.import_tex));
            (self.image_target_texture)(glow::TEXTURE_2D, image.as_ptr());
        }
        self.convert();
        let _ = self.egl.destroy_image(self.display, image);
        Ok(())
    }

    /// Reserva para quando o GNOME manda o quadro em memoria comum.
    pub fn upload_memory(&mut self, data: &[u8], stride: u32, bgr: bool) {
        // O GL le stride * altura bytes: um quadro menor (ou com stride
        // estranho) e descartado em vez de ler fora do buffer.
        let rows = self.height.max(0) as usize;
        if stride < self.width.max(0) as u32 * 4 || data.len() < stride as usize * rows {
            return;
        }
        // SAFETY: contexto ativo; `data` tem stride * altura bytes (checado).
        unsafe {
            let gl = &self.gl;
            gl.bind_texture(glow::TEXTURE_2D, Some(self.import_tex));
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, (stride / 4) as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                self.width,
                self.height,
                0,
                if bgr { glow::BGRA } else { glow::RGBA },
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
        self.convert();
    }

    /// import_tex -> rgb -> (y, uv)
    fn convert(&mut self) {
        let gl = &self.gl;
        // SAFETY: contexto ativo; texturas do tamanho certo.
        unsafe {
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.active_texture(glow::TEXTURE0);
            let pass =
                |prog: glow::Program, src: glow::Texture, dst: glow::Texture, w: i32, h: i32| {
                    gl.framebuffer_texture_2d(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(dst),
                        0,
                    );
                    gl.viewport(0, 0, w, h);
                    gl.use_program(Some(prog));
                    gl.bind_texture(glow::TEXTURE_2D, Some(src));
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                };
            pass(
                self.copy_prog,
                self.import_tex,
                self.rgb,
                self.width,
                self.height,
            );
            pass(
                self.y_prog,
                self.rgb,
                self.y,
                self.enc_width,
                self.enc_height,
            );
            pass(
                self.uv_prog,
                self.rgb,
                self.uv,
                self.enc_width / 2,
                self.enc_height / 2,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            // O GNOME vai reaproveitar o buffer assim que devolvermos.
            gl.finish();
        }
        self.has_frame = true;
    }

    /// Le o ultimo quadro em RGBA (para o print).
    pub fn read_rgba(&self) -> Vec<u8> {
        let mut out = vec![0u8; (self.width * self.height * 4) as usize];
        // SAFETY: contexto ativo; `out` tem o tamanho da textura.
        unsafe {
            let gl = &self.gl;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.rgb),
                0,
            );
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(
                0,
                0,
                self.width,
                self.height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut out)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        out
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

unsafe fn program(gl: &glow::Context, frag: &str) -> Result<glow::Program, String> {
    let prog = gl.create_program()?;
    for (kind, src) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, frag)] {
        let s = gl.create_shader(kind)?;
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            return Err(format!("shader: {}", gl.get_shader_info_log(s)));
        }
        gl.attach_shader(prog, s);
    }
    gl.link_program(prog);
    if !gl.get_program_link_status(prog) {
        return Err(format!("shader: {}", gl.get_program_info_log(prog)));
    }
    gl.use_program(Some(prog));
    if let Some(loc) = gl.get_uniform_location(prog, "tex") {
        gl.uniform_1_i32(Some(&loc), 0);
    }
    Ok(prog)
}
