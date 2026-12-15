//! Draws the app icon and embeds it in the executable.
//!
//! Writes raw 64x64 RGBA for the tray icon and a multi-size .ico embedded as the
//! Windows executable resource.

use std::env;
use std::fs;
use std::path::PathBuf;

/// Renders the icon at `size`x`size` as straight-alpha RGBA, with 4x4 supersampling.
fn render(size: u32) -> Vec<u8> {
    const SS: u32 = 4;
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0f32; 4]; // premultiplied
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = (x as f32 + (sx as f32 + 0.5) / SS as f32) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / SS as f32) / s;
                    let [r, g, b, a] = shade(px, py);
                    acc[0] += r * a;
                    acc[1] += g * a;
                    acc[2] += b * a;
                    acc[3] += a;
                }
            }
            let n = (SS * SS) as f32;
            let a = acc[3] / n;
            let i = ((y * size + x) * 4) as usize;
            if a > 0.0 {
                for c in 0..3 {
                    out[i + c] = ((acc[c] / n / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            out[i + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

fn rounded_box_sdf(dx: f32, dy: f32, half: f32, radius: f32) -> f32 {
    let qx = (dx.abs() - (half - radius)).max(0.0);
    let qy = (dy.abs() - (half - radius)).max(0.0);
    (qx * qx + qy * qy).sqrt() - radius
}

/// Color at normalized coordinates (dark slate tile, teal border, coral record dot).
fn shade(x: f32, y: f32) -> [f32; 4] {
    let (dx, dy) = (x - 0.5, y - 0.5);
    let d = (dx * dx + dy * dy).sqrt();
    if d <= 0.115 {
        return [0.93, 0.28, 0.37, 1.0];
    }

    let outer_frame = rounded_box_sdf(dx, dy, 0.34, 0.10);
    let inner_frame = rounded_box_sdf(dx, dy, 0.24, 0.05);
    if outer_frame <= 0.0 && inner_frame >= 0.0 {
        return [0.12 + 0.02 * y, 0.80 - 0.18 * y, 0.68 + 0.20 * y, 1.0];
    }

    let tile = rounded_box_sdf(dx, dy, 0.45, 0.20);
    if tile <= 0.0 {
        return [0.10 + 0.05 * y, 0.12 + 0.06 * y, 0.16 + 0.08 * y, 1.0];
    }
    [0.0, 0.0, 0.0, 0.0]
}

/// Encodes RGBA images as an .ico with 32-bit BMP entries.
fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&size| bmp_entry(size, &render(size))).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&size, data) in sizes.iter().zip(&images) {
        let dim = if size >= 256 { 0 } else { size as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0, 1, 0, 32, 0]);
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for data in images {
        out.extend_from_slice(&data);
    }
    out
}

fn bmp_entry(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&(size as i32 * 2).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            out.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    let mask_row = size.div_ceil(32) * 4;
    out.resize(out.len() + (mask_row * size) as usize, 0);
    out
}

fn compile_hlsl(source: &str, entry: &std::ffi::CStr, target: &std::ffi::CStr) -> Vec<u8> {
    use std::ffi::c_void;
    use std::ptr;

    type Hmodule = *mut c_void;
    type Farproc = *const c_void;
    type D3dCompileFn = unsafe extern "system" fn(
        src: *const u8,
        src_len: usize,
        name: *const u8,
        defines: *const c_void,
        include: *const c_void,
        entry: *const u8,
        target: *const u8,
        flags1: u32,
        flags2: u32,
        code: *mut *mut ID3DBlob,
        errors: *mut *mut ID3DBlob,
    ) -> i32;

    #[repr(C)]
    struct ID3DBlob {
        vtbl: *const ID3DBlobVtbl,
    }
    #[repr(C)]
    struct ID3DBlobVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut ID3DBlob) -> u32,
        get_buffer_pointer: unsafe extern "system" fn(*mut ID3DBlob) -> *const u8,
        get_buffer_size: unsafe extern "system" fn(*mut ID3DBlob) -> usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const u8) -> Hmodule;
        fn GetProcAddress(module: Hmodule, name: *const u8) -> Farproc;
    }

    unsafe {
        let dll = LoadLibraryA(c"d3dcompiler_47.dll".as_ptr().cast());
        assert!(!dll.is_null(), "failed to load d3dcompiler_47.dll");
        let proc = GetProcAddress(dll, c"D3DCompile".as_ptr().cast());
        assert!(!proc.is_null(), "D3DCompile not found in d3dcompiler_47.dll");
        let d3d_compile: D3dCompileFn = std::mem::transmute(proc);

        let mut code: *mut ID3DBlob = ptr::null_mut();
        let mut errors: *mut ID3DBlob = ptr::null_mut();
        const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;
        let hr = d3d_compile(
            source.as_ptr(),
            source.len(),
            c"cursor.hlsl".as_ptr().cast(),
            ptr::null(),
            ptr::null(),
            entry.as_ptr().cast(),
            target.as_ptr().cast(),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            &mut errors,
        );
        if hr < 0 {
            let msg = if !errors.is_null() {
                let vtbl = &*(*errors).vtbl;
                let ptr = (vtbl.get_buffer_pointer)(errors);
                let len = (vtbl.get_buffer_size)(errors);
                let s = String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned();
                (vtbl.release)(errors);
                s
            } else {
                format!("HRESULT {hr:#010x}")
            };
            panic!("D3DCompile failed: {msg}");
        }
        if !errors.is_null() {
            ((*(*errors).vtbl).release)(errors);
        }
        let vtbl = &*(*code).vtbl;
        let ptr = (vtbl.get_buffer_pointer)(code);
        let len = (vtbl.get_buffer_size)(code);
        let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
        (vtbl.release)(code);
        bytes
    }
}

const CURSOR_VS_HLSL: &str = r#"
cbuffer Rect : register(b0) {
    float4 ndc;
};
struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};
VSOut main(uint id : SV_VertexID) {
    float2 corner = float2(id & 1, id >> 1);
    VSOut o;
    o.pos = float4(ndc.xy + corner * ndc.zw, 0.0, 1.0);
    o.uv  = corner;
    return o;
}
"#;

const CURSOR_PS_HLSL: &str = r#"
Texture2D tex : register(t0);
SamplerState samp : register(s0);
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    return tex.Sample(samp, uv);
}
"#;

const BLIT_VS_HLSL: &str = r#"
cbuffer BlitParams : register(b0) {
    float4 ndc;
    float flip_y;
    float3 pad;
};
struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};
VSOut main(uint id : SV_VertexID) {
    float2 corner = float2(id & 1, id >> 1);
    VSOut o;
    o.pos = float4(ndc.xy + corner * ndc.zw, 0.0, 1.0);
    o.uv  = float2(corner.x, lerp(corner.y, 1.0 - corner.y, flip_y));
    return o;
}
"#;

const BLIT_PS_HLSL: &str = r#"
Texture2D tex : register(t0);
SamplerState samp : register(s0);
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float4 c = tex.Sample(samp, uv);
    return float4(c.rgb, 1.0);
}
"#;

fn build_hook_dll(out: &PathBuf) {
    println!("cargo:rerun-if-changed=crates/hook/Cargo.toml");
    println!("cargo:rerun-if-changed=crates/hook/Cargo.lock");
    println!("cargo:rerun-if-changed=crates/hook/src");
    println!("cargo:rerun-if-changed=crates/hook-ipc/Cargo.toml");
    println!("cargo:rerun-if-changed=crates/hook-ipc/src");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let hook_dir = manifest_dir.join("crates").join("hook");
    let target_dir = out.join("hook-target");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());

    let mut cmd = std::process::Command::new(cargo);
    cmd.current_dir(&hook_dir)
        .args(["build", "--release", "--locked", "--target-dir"])
        .arg(&target_dir);
    for key in [
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTC_WORKSPACE_WRAPPER",
        "CLIPPY_ARGS",
        "CARGO_TARGET_DIR",
    ] {
        cmd.env_remove(key);
    }
    let status = cmd.status().expect("launch cargo build for slimframes_hook");
    assert!(status.success(), "slimframes_hook release build failed");

    let dll_path = target_dir.join("release").join("slimframes_hook.dll");
    let raw = fs::read(&dll_path).expect("read compiled slimframes_hook.dll");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in &raw {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let compressed = miniz_oxide::deflate::compress_to_vec(&raw, 9);
    fs::write(out.join("slimframes_hook.dll.zlib"), compressed).unwrap();
    fs::write(out.join("hook_dll_hash.txt"), format!("{hash:016x}")).unwrap();
}

const APP_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/PM</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    build_hook_dll(&out);
    fs::write(out.join("icon64.rgba"), render(64)).unwrap();
    fs::write(out.join("cursor_vs.dxbc"), compile_hlsl(CURSOR_VS_HLSL, c"main", c"vs_4_0")).unwrap();
    fs::write(out.join("cursor_ps.dxbc"), compile_hlsl(CURSOR_PS_HLSL, c"main", c"ps_4_0")).unwrap();
    fs::write(out.join("blit_vs.dxbc"), compile_hlsl(BLIT_VS_HLSL, c"main", c"vs_4_0")).unwrap();
    fs::write(out.join("blit_ps.dxbc"), compile_hlsl(BLIT_PS_HLSL, c"main", c"ps_4_0")).unwrap();
    let ico_path = out.join("icon.ico");
    fs::write(&ico_path, ico(&[16, 24, 32, 48, 64, 256])).unwrap();

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().unwrap());
    res.set_manifest(APP_MANIFEST);
    res.set("FileDescription", "SlimFrames");
    res.set("ProductName", "SlimFrames");
    res.compile().expect("embed Windows resources");
}
