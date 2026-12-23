#[allow(dead_code)]
#[path = "../../../src/gpu.rs"]
mod gpu;
#[allow(dead_code)]
#[path = "../../../src/stage.rs"]
mod stage;

use stage::{
    loom_clip_pop, loom_clip_push, loom_fade_begin, loom_fade_end, loom_mix_end, loom_quad,
};
use std::{
    sync::{OnceLock, mpsc},
    time::Duration,
};

const SIZE: [u32; 2] = [37, 23];
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const WHITE: [u8; 4] = [255; 4];
const GREEN: u32 = 0x00ff00ff;
const RED: u32 = 0xff0000ff;
const BLUE: u32 = 0x0000ffff;
const FADED_RED: [u8; 4] = [255, 128, 128, 255];
const FADED_BLUE: [u8; 4] = [128, 128, 255, 255];

struct Harness {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: gpu::Renderer,
}

struct Frame {
    stride: usize,
    bytes: Vec<u8>,
}

impl Harness {
    fn new() -> Self {
        static GPU: OnceLock<(wgpu::Device, wgpu::Queue)> = OnceLock::new();
        let (device, queue) = GPU.get_or_init(|| {
            pollster::block_on(async {
                let instance = wgpu::Instance::new(
                    wgpu::InstanceDescriptor::new_without_display_handle_from_env(),
                );
                let adapter = instance
                    .request_adapter(&Default::default())
                    .await
                    .expect("no headless WGPU adapter");
                eprintln!("Android renderer test adapter: {:?}", adapter.get_info());
                adapter
                    .request_device(&wgpu::DeviceDescriptor {
                        required_limits: wgpu::Limits::downlevel_defaults()
                            .using_resolution(adapter.limits()),
                        ..Default::default()
                    })
                    .await
                    .expect("could not create headless WGPU device")
            })
        });
        Self {
            device: device.clone(),
            queue: queue.clone(),
            renderer: gpu::Renderer::new(device.clone(), queue.clone(), FORMAT),
        }
    }

    fn render(&mut self, [width, height]: [u32; 2]) -> Frame {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("compositing test target"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = target.create_view(&Default::default());
        stage::stage(|s| s.draw_to_view(&mut self.renderer, &view));

        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let stride = (width * 4).div_ceil(alignment) * alignment;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("compositing test readback"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            size,
        );
        let submission = self
            .queue
            .submit([encoder.finish()])
            .expect("could not submit readback");
        let slice = buffer.slice(..);
        let (complete, result) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |status| {
            complete.send(status).unwrap()
        });
        let timeout = Duration::from_secs(15);
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(timeout),
            })
            .expect("WGPU readback submission did not finish");
        result
            .recv_timeout(timeout)
            .expect("no WGPU readback callback")
            .expect("could not map readback");
        let bytes = slice
            .get_mapped_range()
            .expect("could not read mapped buffer")
            .to_vec();
        buffer.unmap();
        Frame {
            stride: stride as usize,
            bytes,
        }
    }
}

impl Frame {
    #[track_caller]
    fn expect_pixel(&self, x: usize, y: usize, expected: [u8; 4]) {
        let start = y * self.stride + x * 4;
        let actual: [u8; 4] = self.bytes[start..start + 4].try_into().unwrap();
        assert!(
            actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
            "pixel ({x}, {y}) was {actual:?}, expected {expected:?} ±1",
        );
    }
}

fn begin(size: [u32; 2], scale: f32) {
    stage::stage(|s| s.begin(size, scale));
}

fn quad(x: f32, y: f32, w: f32, h: f32, color: u32) {
    loom_quad(x, y, w, h, 0., 0., 0., 0., color, 0., 0);
}

fn overlapping_quads(alpha: u8) {
    quad(3., 4., 16., 13., RED & !0xff | u32::from(alpha));
    quad(11., 4., 17., 13., BLUE & !0xff | u32::from(alpha));
}

#[test]
fn gradient_stops_follow_the_offset_group_viewport() {
    begin(SIZE, 1.);
    assert!(loom_fade_begin());
    stage::loom_gradient(90.);
    stage::loom_gradient_stop(0., RED);
    stage::loom_gradient_stop(0.25, GREEN);
    stage::loom_gradient_stop(1., BLUE);
    quad(3., 4., 22., 11., RED);
    assert!(loom_fade_end(0.5));

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(2, 9, WHITE);
    frame.expect_pixel(8, 9, [128, 255, 128, 255]);
    frame.expect_pixel(19, 9, [128, 170, 213, 255]);
    frame.expect_pixel(25, 9, WHITE);
}

#[test]
fn opacity_is_applied_to_the_group_after_opaque_children_overlap() {
    begin(SIZE, 1.);
    assert!(loom_fade_begin());
    overlapping_quads(255);
    assert!(loom_fade_end(0.5));

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(6, 9, FADED_RED);
    frame.expect_pixel(14, 9, FADED_BLUE);
    frame.expect_pixel(23, 9, FADED_BLUE);
    frame.expect_pixel(30, 9, WHITE);
}

#[test]
fn transparent_group_holes_keep_the_backdrop_and_translucent_children_blend() {
    begin(SIZE, 1.);
    quad(28., 0., 9., 23., GREEN);
    assert!(loom_fade_begin());
    quad(1., 1., 34., 21., 0xff00ff00);
    overlapping_quads(128);
    assert!(loom_fade_end(0.5));

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(2, 9, WHITE);
    frame.expect_pixel(6, 9, [255, 191, 191, 255]);
    frame.expect_pixel(14, 9, [191, 159, 223, 255]);
    frame.expect_pixel(23, 9, [191, 191, 255, 255]);
    frame.expect_pixel(30, 9, [0, 255, 0, 255]);
}

#[test]
fn nested_capture_composites_into_its_parent_in_draw_order() {
    begin(SIZE, 1.);
    assert!(loom_fade_begin());
    quad(0., 4., 3., 13., RED);
    assert!(loom_fade_begin());
    overlapping_quads(255);
    assert!(loom_fade_end(0.5));
    quad(16., 4., 5., 13., GREEN);
    assert!(loom_fade_end(0.5));

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(1, 9, FADED_RED);
    frame.expect_pixel(6, 9, [255, 191, 191, 255]);
    frame.expect_pixel(14, 9, [191, 191, 255, 255]);
    frame.expect_pixel(18, 9, [128, 255, 128, 255]);
    frame.expect_pixel(23, 9, [191, 191, 255, 255]);
}

#[test]
fn nested_fades_finish_in_one_pass_near_the_texture_budget() {
    begin(SIZE, 1.);
    for width in [37., 33.] {
        assert!(loom_fade_begin());
        quad(0., 0., width, 23., 0xffffffff);
        assert!(loom_fade_end(0.5));
    }

    assert!(loom_fade_begin());
    quad(3., 4., 16., 13., RED);
    assert!(loom_fade_begin());
    for _ in 0..5 {
        assert!(loom_fade_begin());
    }
    assert!(loom_fade_begin());
    quad(11., 7., 4., 6., RED);
    quad(13., 7., 4., 6., BLUE);
    assert!(!loom_fade_begin());
    quad(11., 7., 1., 1., GREEN & !0xff | 128);
    assert!(loom_fade_end(0.5));
    for _ in 0..5 {
        assert!(loom_fade_end(1.));
    }
    quad(20., 7., 5., 6., GREEN);
    assert!(loom_fade_end(0.5));
    quad(16., 10., 12., 7., BLUE);
    assert!(loom_fade_end(0.5));

    assert!(loom_fade_begin());
    quad(29., 4., 4., 8., RED);
    quad(31., 4., 4., 8., GREEN);
    assert!(loom_fade_end(0.5));

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(5, 9, FADED_RED);
    frame.expect_pixel(11, 7, [239, 128, 112, 255]);
    frame.expect_pixel(14, 9, [223, 112, 144, 255]);
    frame.expect_pixel(18, 11, [128, 64, 191, 255]);
    frame.expect_pixel(22, 9, [191, 255, 191, 255]);
    frame.expect_pixel(31, 9, [128, 255, 128, 255]);
    frame.expect_pixel(36, 9, WHITE);
}

#[test]
fn capture_respects_scoped_clips_at_device_scale() {
    begin(SIZE, 2.);
    loom_clip_push(3., 2., 10., 8.);
    assert!(loom_fade_begin());
    loom_clip_push(7., 0., 10., 10.);
    quad(0., 0., 18., 11., BLUE);
    loom_clip_pop();
    quad(3., 7., 3., 2., RED);
    assert!(loom_fade_end(0.5));
    loom_clip_pop();
    quad(1., 1., 1., 3., GREEN);

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(3, 5, [0, 255, 0, 255]);
    frame.expect_pixel(9, 7, WHITE);
    frame.expect_pixel(9, 16, FADED_RED);
    frame.expect_pixel(17, 2, WHITE);
    frame.expect_pixel(17, 7, FADED_BLUE);
    frame.expect_pixel(17, 21, WHITE);
    frame.expect_pixel(29, 7, WHITE);
}

#[test]
fn mask_coverage_combines_with_group_opacity() {
    begin(SIZE, 1.);
    assert!(loom_fade_begin());
    quad(3., 4., 16., 13., RED);
    stage::stage(|s| s.mask([11., 4., 12., 13.], stage::rgba(BLUE), &[128; 12 * 13]));
    assert!(loom_fade_end(0.5));

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(6, 9, FADED_RED);
    frame.expect_pixel(14, 9, [191, 128, 192, 255]);
    frame.expect_pixel(21, 9, [191, 191, 255, 255]);
    frame.expect_pixel(25, 9, WHITE);
}

#[test]
fn unsupported_mix_discards_capture_before_one_fallback_draw() {
    const MULTIPLY_MODE: u32 = 1;

    begin(SIZE, 1.);
    quad(1., 4., 3., 13., RED);
    assert!(loom_fade_begin());
    quad(6., 4., 14., 13., BLUE);
    assert!(!loom_mix_end(MULTIPLY_MODE, true, 0.5));
    quad(6., 4., 14., 13., BLUE & !0xff | 128);
    assert!(!loom_fade_end(0.5));
    assert!(loom_fade_begin());
    quad(24., 4., 10., 13., GREEN);
    assert!(loom_fade_end(0.5));

    let frame = Harness::new().render(SIZE);
    frame.expect_pixel(2, 9, [255, 0, 0, 255]);
    frame.expect_pixel(12, 9, FADED_BLUE);
    frame.expect_pixel(21, 9, WHITE);
    frame.expect_pixel(28, 9, [128, 255, 128, 255]);
}

#[test]
fn new_frame_clears_commands_clips_and_unfinished_capture() {
    let mut harness = Harness::new();
    begin(SIZE, 1.);
    assert!(!loom_fade_end(0.5));
    assert!(loom_fade_begin());
    quad(3., 4., 16., 13., RED);
    let _ = loom_fade_end(0.);
    assert!(loom_fade_begin());
    quad(11., 4., 17., 13., BLUE);
    assert!(loom_fade_end(0.5));
    let first = harness.render(SIZE);
    first.expect_pixel(6, 9, WHITE);
    first.expect_pixel(14, 9, FADED_BLUE);

    loom_clip_push(0., 0., 1., 1.);
    assert!(loom_fade_begin());
    quad(0., 0., 1., 1., RED);
    let resized = [29, 19];
    begin(resized, 1.);
    assert!(!loom_fade_end(0.5));
    assert!(loom_fade_begin());
    quad(15., 8., 8., 6., GREEN);
    assert!(loom_fade_end(0.5));
    let second = harness.render(resized);
    second.expect_pixel(0, 0, WHITE);
    second.expect_pixel(12, 9, WHITE);
    second.expect_pixel(19, 10, [128, 255, 128, 255]);
}
