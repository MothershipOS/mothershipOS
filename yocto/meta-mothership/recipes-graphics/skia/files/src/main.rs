//! An offscreen GLES surface, one runtime effect on it, one pixel read back and a PNG of it: what mothershipOS's touch UI
//! needs of Skia. It runs on a phone or a PC with a GPU driver, without a window system.

use khronos_egl as egl;
use skia_safe::{Color, EncodedImageFormat, ISize, ImageInfo, Paint, Rect, RuntimeEffect, gpu};

const SHADER: &str = "half4 main(float2 p) { return half4(0.0, 1.0, 0.0, 1.0); }";

fn main() {
    let egl = egl::Instance::new(egl::Static);
    // EGL_PLATFORM_SURFACELESS_MESA
    let display = unsafe { egl.get_platform_display(0x31dd, egl::DEFAULT_DISPLAY, &[egl::ATTRIB_NONE]) }.expect("no EGL display");
    egl.initialize(display).expect("eglInitialize");
    egl.bind_api(egl::OPENGL_ES_API).expect("eglBindAPI");
    let want = [egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::SURFACE_TYPE, egl::PBUFFER_BIT, egl::NONE];
    let config = egl.choose_first_config(display, &want).expect("eglChooseConfig").expect("no GLES 3 config");
    let context = egl.create_context(display, config, None, &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE]).expect("eglCreateContext");
    egl.make_current(display, None, None, Some(context)).expect("eglMakeCurrent");

    let interface = gpu::gl::Interface::new_load_with(|name| egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const _));
    let mut gpu_context = gpu::direct_contexts::make_gl(interface.expect("no GL interface"), None).expect("no Ganesh context");
    let info = ImageInfo::new_n32_premul(ISize::new(64, 64), None);
    let mut surface = gpu::surfaces::render_target(&mut gpu_context, gpu::Budgeted::Yes, &info, None, None, None, None, None).expect("no surface");

    let effect = RuntimeEffect::make_for_shader(SHADER, None).expect("the shader doesn't compile");
    let mut paint = Paint::default();
    paint.set_shader(effect.make_shader(skia_safe::Data::new_empty(), &[], None));
    surface.canvas().clear(Color::BLACK);
    surface.canvas().draw_rect(Rect::from_wh(64.0, 64.0), &paint);
    gpu_context.flush_and_submit();

    let image = surface.image_snapshot();
    let mut pixel = [0u8; 4];
    let one = ImageInfo::new_n32_premul(ISize::new(1, 1), None);
    assert!(surface.read_pixels(&one, &mut pixel, 4, (32, 32)), "no pixels");
    assert_eq!(pixel[1], 255, "not green: {pixel:?}");
    let png = image.encode(Some(&mut gpu_context), EncodedImageFormat::PNG, None).expect("no PNG");
    println!("Skia draws: {pixel:?}, PNG of {} bytes", png.len());
}
