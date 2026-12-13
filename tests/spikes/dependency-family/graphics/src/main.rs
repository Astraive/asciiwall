//! Compile/link probe: touches one type from each crate of the candidate family
//! so version incoherence (duplicate raw-window-handle/wgpu/winit) fails to build.
//! It does not open a window or prove runtime surface creation.
use raw_window_handle::HasWindowHandle;

fn takes_surface_target<T: HasWindowHandle>(_: &T) {}

fn main() {
    let _ = takes_surface_target::<winit::window::Window>;
    let _ = std::mem::size_of::<egui_wgpu::RendererOptions>();
    let _ = std::mem::size_of::<egui::Context>();
    let _ = std::mem::size_of::<wgpu::InstanceDescriptor>();
    println!("family-probe-linked");
}
