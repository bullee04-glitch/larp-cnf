//! Reflex 2 Frame Warp (`nvngx_latewarp.dll`, NGX feature 15) between the
//! title's frames and their present: the frame just rendered is warped from
//! the camera it was drawn with to the camera the mouse points at by the
//! time it is shown, cutting camera-turn latency without generating frames.
//!
//! Opt-in (`LARP_FRAME_WARP=1`): the runtime DLL is NVIDIA's, shipped by
//! games that integrate Reflex 2 (e.g. THE FINALS); NGX finds it next to the
//! executable or in its models folder, and creation simply fails soft (said
//! once, warp off) when it is not there. One warp per presented frame, only
//! with frame generation off: with DLSS-G on the generated pictures would
//! each need their own warp (the ReShade experiment does that; not here yet).
//!
//! The target camera is predicted, not guessed: successive rendered cameras
//! (the same matrices the DLSS dispatch names) paired with the raw mouse
//! counts accumulated between them fit yaw/pitch radians per count, and the
//! counts accumulated since this frame's camera was latched rotate it to
//! the newest camera. No delta or no fit yet: the frame is presented as is.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::dlss::{Map, succeeded};
use crate::host::Host;

const FEATURE_LATEWARP: i32 = 15;

/// Raw mouse counts accumulated by the layer's input (`larp_hle` mouse):
/// the total since the process started, snapshotted beside each frame's
/// camera to predict the newest one.
static MOUSE_DX: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static MOUSE_DY: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Adds raw mouse counts from the layer's input pump.
pub fn add_mouse_counts(dx: i32, dy: i32) {
    MOUSE_DX.fetch_add(i64::from(dx), Relaxed);
    MOUSE_DY.fetch_add(i64::from(dy), Relaxed);
}

/// The accumulated raw mouse counts (`(x, y)`).
pub(crate) fn mouse_counts() -> (i64, i64) {
    (MOUSE_DX.load(Relaxed), MOUSE_DY.load(Relaxed))
}

/// Whether Frame Warp is asked for (`LARP_FRAME_WARP=1`/`on`/`true`).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_FRAME_WARP")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    })
}

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for i in 0..4 {
        for k in 0..4 {
            let aik = a[i][k];
            if aik != 0.0 {
                for j in 0..4 {
                    out[i][j] += aik * b[k][j];
                }
            }
        }
    }
    out
}

/// Inverse of a rigid view matrix (rotation rows `r`, translation row `t`):
/// rows become the transposed rotation, translation `-t * R^T`.
fn inverse_rigid(m: &M4) -> M4 {
    let mut inv = [[0.0; 4]; 4];
    for i in 0..3 {
        for j in 0..3 {
            inv[i][j] = m[j][i];
        }
    }
    for j in 0..3 {
        inv[3][j] = -(m[3][0] * m[j][0] + m[3][1] * m[j][1] + m[3][2] * m[j][2]);
    }
    inv[3][3] = 1.0;
    inv
}

fn rot_y(yaw: f64) -> M4 {
    let (s, c) = yaw.sin_cos();
    [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

fn rot_x(pitch: f64) -> M4 {
    let (s, c) = pitch.sin_cos();
    [[1.0, 0.0, 0.0, 0.0], [0.0, c, s, 0.0], [0.0, -s, c, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

/// Yaw (about the up axis) and pitch (about the right axis) of a camera-space
/// rotation, row-vector DirectX convention (the builders' inverse).
fn yaw_pitch(r: &M4) -> (f64, f64) {
    (r[2][0].atan2(r[0][0]), r[1][2].atan2(r[1][1]))
}

fn to_f32(m: &M4) -> [f32; 16] {
    let mut out = [0f32; 16];
    for (i, row) in m.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&[row[0] as f32, row[1] as f32, row[2] as f32, row[3] as f32]);
    }
    out
}

struct State {
    feature: *mut c_void,
    map: Option<Map>,
    allocator: Option<ID3D12CommandAllocator>,
    list: Option<ID3D12GraphicsCommandList>,
    fence: Option<ID3D12Fence>,
    event: usize,
    fence_value: u64,
    output: Option<ID3D12Resource>,
    out_key: (u64, u64, i32),
    out_state: D3D12_RESOURCE_STATES,
    frame_id: u32,
    mats: [[f32; 16]; 4],
    last_latch: Option<(M4, (i64, i64))>,
    yaw_rate: f64,
    pitch_rate: f64,
    fit_samples: u32,
    /// The previous warp's input copies, kept until the fence wait that
    /// precedes the next warp proves the GPU is done with them.
    held: Option<Arc<crate::dlssfg::InputCopies>>,
    failed: bool,
    said: bool,
    fit_said: bool,
}

// SAFETY: every NGX/D3D12 call goes under `crate::dlss::lock()` and this
// state's own mutex, on the presenting thread.
unsafe impl Send for State {}
unsafe impl Sync for State {}

static STATE: Mutex<Option<Box<State>>> = Mutex::new(None);
static WARPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn state() -> std::sync::MutexGuard<'static, Option<Box<State>>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn new() -> State {
        State {
            feature: std::ptr::null_mut(),
            map: None,
            allocator: None,
            list: None,
            fence: None,
            event: 0,
            fence_value: 0,
            output: None,
            out_key: (0, 0, 0),
            out_state: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            frame_id: 0,
            mats: [[0.0; 16]; 4],
            last_latch: None,
            yaw_rate: 0.0,
            pitch_rate: 0.0,
            fit_samples: 0,
            held: None,
            failed: false,
            said: false,
            fit_said: false,
        }
    }

    fn say(&mut self, msg: &str) {
        if !self.said {
            self.said = true;
            tracing::info!("frame warp (LARP_FRAME_WARP): {msg}");
        }
    }

    /// Waits for the previous warp's command list before its allocator is
    /// reset for reuse; a timeout skips this frame's warp (the allocator is
    /// left untouched for the next attempt).
    fn wait_reuse(&self) -> bool {
        if self.fence_value == 0 {
            return true;
        }
        let Some(fence) = &self.fence else { return true };
        // SAFETY: our fence and event; the event is signalled at `fence_value`.
        let after = unsafe { fence.GetCompletedValue() >= self.fence_value };
        if after {
            return true;
        }
        unsafe {
            let _ = fence.SetEventOnCompletion(self.fence_value, windows::Win32::Foundation::HANDLE(self.event as *mut c_void));
        }
        // SAFETY: our event handle, a bounded wait.
        let waited = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(self.event as *mut c_void, 50) };
        waited == 0 // WAIT_OBJECT_0
    }

    fn ensure_feature(&mut self, host: &Host, picture: [u32; 2], format: DXGI_FORMAT) -> bool {
        let key = (u64::from(picture[0]), u64::from(picture[1]), format.0);
        let ngx = match crate::dlss::ngx() {
            Some(ngx) => ngx,
            None => {
                self.say("NGX core not loaded; Frame Warp off");
                self.failed = true;
                return false;
            }
        };
        let _held = crate::dlss::lock();
        // Allocator/list/fence, made once.
        if self.allocator.is_none() {
            let made: windows::core::Result<_> = (|| {
                let allocator = unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
                let list: ID3D12GraphicsCommandList =
                    unsafe { host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)? };
                // SAFETY: our own list.
                unsafe { list.Close()? };
                let fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
                Ok((allocator, list, fence))
            })();
            match made {
                Ok((allocator, list, fence)) => {
                    self.allocator = Some(allocator);
                    self.list = Some(list);
                    self.fence = Some(fence);
                    // SAFETY: a manual-reset event of ours for the fence.
                    let event = unsafe {
                        windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 0, 0, std::ptr::null())
                    };
                    if event.is_null() {
                        self.say("no event for the warp fence; Frame Warp off");
                        self.failed = true;
                        return false;
                    }
                    self.event = event as usize;
                }
                Err(e) => {
                    self.say(&format!("no warp list could be made ({e}); Frame Warp off"));
                    self.failed = true;
                    return false;
                }
            }
        }
        if self.out_key == key && !self.feature.is_null() {
            return true;
        }
        // (Re)create the feature and output for this picture size/format.
        if !self.feature.is_null() {
            // SAFETY: our feature handle, GPU idle at the reuse wait above.
            unsafe { (ngx.release)(self.feature) };
            self.feature = std::ptr::null_mut();
        }
        self.output = None;
        self.out_key = key;
        self.out_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        if self.map.is_none() {
            let mut params = std::ptr::null_mut();
            // SAFETY: the export; it writes the map's pointer.
            let result = unsafe { (ngx.allocate)(&mut params) };
            if !succeeded(result) || params.is_null() {
                let text = crate::dlss::result_text(result);
                self.say(&format!("no NGX parameter map ({text}); Frame Warp off"));
                self.failed = true;
                return false;
            }
            self.map = Some(Map { params, layout: ngx.layout });
        }
        let map = self.map.unwrap();
        map.set_u32(c"CreationNodeMask", 1);
        map.set_u32(c"VisibilityNodeMask", 1);
        map.set_u32(c"Latewarp.Output.Width", picture[0]);
        map.set_u32(c"Latewarp.Output.Height", picture[1]);
        let list = self.list.as_ref().unwrap();
        let allocator = self.allocator.as_ref().unwrap();
        // SAFETY: an open list of ours (reset by the caller), a map of the
        // core's and its out pointer.
        let reset = unsafe { allocator.Reset() }.and_then(|()| unsafe { list.Reset(allocator, None) });
        if let Err(e) = reset {
            self.say(&format!("warp list would not reset ({e}); Frame Warp off"));
            self.failed = true;
            return false;
        }
        let mut handle = std::ptr::null_mut();
        let result = unsafe { (ngx.create)(list.as_raw(), FEATURE_LATEWARP, map.params, &mut handle) };
        if !succeeded(result) || handle.is_null() {
            let text = crate::dlss::result_text(result);
            self.say(&format!(
                "the Latewarp feature could not be made ({text}); is nvngx_latewarp.dll next to larp.exe (from THE FINALS)? Frame Warp off"
            ));
            self.failed = true;
            return false;
        }
        self.feature = handle;
        // The output texture: the picture's format (so the copy back needs
        // no conversion), created for typed UAV read/write.
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(picture[0]),
            Height: picture[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
        };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: plain creation into our out pointer.
        let made = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                (&raw const desc).cast(),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &raw mut texture,
            )
        };
        match (made, texture) {
            (Ok(()), Some(output)) => {
                self.output = Some(output);
                self.say(&format!(
                    "Frame Warp feature made {}x{} format {}; warping to the newest mouse camera",
                    picture[0], picture[1], format.0
                ));
                true
            }
            (result, _) => {
                let text = match result {
                    Ok(()) => "no texture".to_owned(),
                    Err(e) => crate::dlss::result_text(e.code().0 as u32),
                };
                self.say(&format!("no warp output texture ({text}); Frame Warp off"));
                self.failed = true;
                false
            }
        }
    }
}

/// Warps `shown` (the frame about to be presented, overwritten in place with
/// the warped picture) when Frame Warp is on and the newest camera can be
/// predicted from the mouse counts since this frame's camera was latched.
/// Returns whether it warped. `view` is the rendered frame's camera (from
/// the DLSS dispatch); `counts_at_latch` the mouse totals then.
pub(crate) fn try_warp(
    host: &Host,
    shown: &crate::resource::HostTexture,
    hudless: Option<&ID3D12Resource>,
    depth: &ID3D12Resource,
    depth_inverted: bool,
    view: &crate::dlssfg::View,
    counts_at_latch: (i64, i64),
    held_copies: Arc<crate::dlssfg::InputCopies>,
    picture: [u32; 2],
    format: DXGI_FORMAT,
) -> bool {
    if !enabled() {
        return false;
    }
    let Some(hudless) = hudless else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!("frame warp: no hudless copy for this frame; skipping (hudless capture wanted but nothing submitted?)");
        }
        SKIPPED.fetch_add(1, Relaxed);
        return false;
    };
    let mut guard = state();
    let st = guard.get_or_insert_with(|| Box::new(State::new()));
    if st.failed {
        return false;
    }
    // Fit the mouse sensitivity from the last latch pair.
    let to_world = view.to_world;
    if let Some((prev_world, prev_counts)) = st.last_latch {
        let dx = counts_at_latch.0 - prev_counts.0;
        let dy = counts_at_latch.1 - prev_counts.1;
        if dx != 0 || dy != 0 {
            let rel = mul(&to_world, &inverse_rigid(&prev_world));
            let (yaw, pitch) = yaw_pitch(&rel);
            // Only pairs where the camera actually turned teach anything:
            // counts moving while the camera stands (menus, loading) would
            // fit a zero rate and warp nowhere. A position jump (spawn,
            // teleport, cut) is not a mouse turn either, however it rotates.
            let jumped = ((to_world[3][0] - prev_world[3][0]).powi(2)
                + (to_world[3][1] - prev_world[3][1]).powi(2)
                + (to_world[3][2] - prev_world[3][2]).powi(2))
                .sqrt()
                > 2.0;
            static PAIR_LOGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if PAIR_LOGS.fetch_add(1, Relaxed) < 12 {
                tracing::info!(
                    yaw, pitch, dx, dy, jumped,
                    "frame warp pair: measured rotation vs mouse counts"
                );
            }
            let mut learned = false;
            if !jumped && dx != 0 && yaw.abs() > 1e-3 && yaw.abs() < 0.6 {
                let inst = yaw / dx as f64;
                if inst.abs() <= 0.01 {
                    st.yaw_rate = if st.fit_samples == 0 { inst } else { st.yaw_rate * 0.85 + inst * 0.15 };
                    learned = true;
                }
            }
            if !jumped && dy != 0 && pitch.abs() > 1e-3 && pitch.abs() < 0.6 {
                let inst = pitch / dy as f64;
                if inst.abs() <= 0.01 {
                    st.pitch_rate = if st.fit_samples == 0 { inst } else { st.pitch_rate * 0.85 + inst * 0.15 };
                    learned = true;
                }
            }
            if learned {
                let before = st.fit_samples;
                st.fit_samples += 1;
                if matches!(st.fit_samples, 1 | 4) && before < st.fit_samples {
                    tracing::info!(
                        samples = st.fit_samples,
                        yaw_rate = st.yaw_rate,
                        pitch_rate = st.pitch_rate,
                        measured_yaw = yaw,
                        measured_pitch = pitch,
                        dx,
                        dy,
                        "frame warp: fitting mouse sensitivity"
                    );
                }
            }
        }
    }
    st.last_latch = Some((to_world, counts_at_latch));
    if st.fit_samples >= 8 && !st.fit_said {
        st.fit_said = true;
        tracing::info!(
            yaw_rate = st.yaw_rate,
            pitch_rate = st.pitch_rate,
            "frame warp: mouse sensitivity fitted; warping to the newest mouse camera"
        );
    }
    let (now_x, now_y) = mouse_counts();
    let (dx, dy) = (now_x - counts_at_latch.0, now_y - counts_at_latch.1);
    if st.fit_samples < 8 || (st.yaw_rate == 0.0 && st.pitch_rate == 0.0) {
        SKIPPED.fetch_add(1, Relaxed);
        return false;
    }
    let yaw = (dx as f64 * st.yaw_rate).clamp(-0.35, 0.35);
    let pitch = (dy as f64 * st.pitch_rate).clamp(-0.35, 0.35);
    if yaw.abs() < 1e-4 && pitch.abs() < 1e-4 {
        SKIPPED.fetch_add(1, Relaxed);
        return false;
    }
    if !st.wait_reuse() {
        SKIPPED.fetch_add(1, Relaxed);
        return false;
    }
    // The previous warp's copies are done with (waited above): let go.
    st.held = None;
    if !st.ensure_feature(host, picture, format) {
        return false;
    }
    let Some(output) = st.output.clone() else { return false };
    let Some(allocator) = st.allocator.clone() else { return false };
    let Some(list) = st.list.clone() else { return false };
    let Some(fence) = st.fence.clone() else { return false };
    let ngx = match crate::dlss::ngx() {
        Some(ngx) => ngx,
        None => return false,
    };
    let map = st.map.unwrap();
    // Target camera: the rendered one rotated by the predicted turn.
    let pred = mul(&rot_y(yaw), &rot_x(pitch));
    let target_world = mul(&pred, &to_world);
    let target_from = inverse_rigid(&target_world);
    st.mats[0] = to_f32(&target_from);
    st.mats[1] = to_f32(&view.to_clip);
    st.mats[2] = to_f32(&view.from_world);
    st.mats[3] = to_f32(&view.to_clip);
    let _held = crate::dlss::lock();
    // SAFETY: plain object creation.
    let recorded = unsafe {
        (|| -> windows::core::Result<()> {
            allocator.Reset()?;
            list.Reset(&allocator, None)?;
            let (r1, _b1) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
            let (r2, b2) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_DEST);
            crate::barriers::record_textures(&list, &r1);
            if st.out_state != D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                list.ResourceBarrier(&[crate::host::transition(
                    &output,
                    st.out_state,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                st.out_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            }
            // NGX replaces the descriptor heaps on the list; it is ours alone.
            map.set_resource(c"Latewarp.Backbuffer", shown.texture.as_raw() as *mut c_void);
            map.set_resource(c"Latewarp.HudlessColor", hudless.as_raw() as *mut c_void);
            map.set_resource(c"Depth", depth.as_raw() as *mut c_void);
            map.set_resource(c"Output", output.as_raw() as *mut c_void);
            map.set_resource(c"MotionVectors", std::ptr::null_mut());
            map.set_resource(c"Latewarp.UIColorAlpha", std::ptr::null_mut());
            map.set_resource(c"Latewarp.NoWarpMask", std::ptr::null_mut());
            map.set_pointer(c"Latewarp.MatrixBuffer", std::ptr::null());
            map.set_pointer(c"Latewarp.WorldToViewMatrix", st.mats[0].as_ptr().cast());
            map.set_pointer(c"Latewarp.ViewToClipMatrix", st.mats[1].as_ptr().cast());
            map.set_pointer(c"Latewarp.PrevRenderedWorldToViewMatrix", st.mats[2].as_ptr().cast());
            map.set_pointer(c"Latewarp.PrevRenderedViewToClipMatrix", st.mats[3].as_ptr().cast());
            map.set_i32(c"Latewarp.DepthInverted", if depth_inverted { 1 } else { 0 });
            map.set_u32(c"Latewarp.EvalFlags", 0);
            map.set_u32(c"Latewarp.IsRenderedFrame", 0);
            st.frame_id += 1;
            map.set_u32(c"Latewarp.FrameID", st.frame_id);
            let result = (ngx.evaluate)(list.as_raw(), st.feature, map.params, std::ptr::null());
            if !succeeded(result) {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(result as i32)));
            }
            crate::barriers::record_textures(&list, &r2);
            list.ResourceBarrier(&[crate::host::transition(
                &output,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            st.out_state = D3D12_RESOURCE_STATE_COPY_SOURCE;
            list.CopyResource(&shown.texture, &output);
            crate::barriers::record_textures(&list, &b2);
            list.Close()?;
            Ok(())
        })()
    };
    if let Err(e) = recorded {
        if st.failed {
            return false;
        }
        st.say(&format!("a warp could not be recorded ({e}); Frame Warp off"));
        st.failed = true;
        SKIPPED.fetch_add(1, Relaxed);
        return false;
    }
    let casted = match list.cast::<ID3D12CommandList>() {
        Ok(casted) => casted,
        Err(e) => {
            st.say(&format!("the warp list would not cast ({e}); Frame Warp off"));
            st.failed = true;
            return false;
        }
    };
    // SAFETY: closed lists and our graphics queue.
    unsafe { host.graphics_queue().ExecuteCommandLists(&[Some(casted)]) };
    st.fence_value += 1;
    // SAFETY: our queue and fence.
    let _ = unsafe { host.graphics_queue().Signal(&fence, st.fence_value) };
    st.held = Some(held_copies);
    WARPED.fetch_add(1, Relaxed);
    true
}

/// Frames warped so far (for the log line at the next report point).
#[allow(dead_code)]
pub(crate) fn warped() -> u64 {
    WARPED.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaw_pitch_roundtrip_through_builders() {
        for (yaw, pitch) in [(0.0, 0.0), (0.1, -0.05), (-0.3, 0.2), (0.02, 0.01)] {
            let r = mul(&rot_y(yaw), &rot_x(pitch));
            let (y2, p2) = yaw_pitch(&r);
            assert!((y2 - yaw).abs() < 1e-9, "yaw {yaw} vs {y2}");
            assert!((p2 - pitch).abs() < 1e-9, "pitch {pitch} vs {p2}");
        }
    }

    #[test]
    fn rigid_inverse_roundtrips() {
        let m: M4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [3.0, -2.0, 5.0, 1.0]];
        let r = mul(&rot_y(0.4), &rot_x(-0.2));
        let m = mul(&r, &m);
        let id = mul(&m, &inverse_rigid(&m));
        for i in 0..4 {
            for j in 0..4 {
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((id[i][j] - want).abs() < 1e-9, "[{i}][{j}] {} vs {want}", id[i][j]);
            }
        }
    }

    #[test]
    fn enabled_only_for_explicit_values() {
        let on = |v: Option<&str>| matches!(v.map(str::trim), Some("1" | "on" | "true"));
        assert!(on(Some("1")));
        assert!(on(Some(" on ")));
        assert!(!on(Some("0")));
        assert!(!on(None));
    }
}
