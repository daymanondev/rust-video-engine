//! Minimal `dlopen`-based ONNX Runtime C API wrapper (zero Cargo dependencies)
//! and isolated `dialogue-worker` execution for Bandit v2 and UVR MDX-Net models.
use super::{
    models::ort_library_path,
    read_stereo_wav_48k,
    stft::{istft_centered, process_bandit_chunked, resample_stereo, stft_centered},
    write_stereo_wav_48k,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    mem::transmute,
    path::Path,
    ptr,
};

const RTLD_LAZY: c_int = 0x1;
const RTLD_LOCAL: c_int = 0x4;
const ORT_API_VERSION_REQUEST: u32 = 17;
const ORT_LOGGING_LEVEL_ERROR: c_int = 3;
const ORT_ENABLE_ALL: c_int = 99;
const ORT_TENSOR_ELEMENT_DATA_TYPE_FLOAT: c_int = 1;
const ORT_ARENA_ALLOCATOR: c_int = 1;
const ORT_MEM_TYPE_DEFAULT: c_int = 0;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

#[repr(C)]
struct OrtApiBase {
    get_api: extern "C" fn(u32) -> *const *const c_void,
    get_version_string: extern "C" fn() -> *const c_char,
}

type OrtEnv = c_void;
type OrtStatus = c_void;
type OrtMemoryInfo = c_void;
type OrtSession = c_void;
type OrtValue = c_void;
type OrtTypeInfo = c_void;
type OrtTensorTypeAndShapeInfo = c_void;
type OrtSessionOptions = c_void;
type OrtAllocator = c_void;
type OrtRunOptions = c_void;

// Verified slot indices from `onnxruntime_c_api.h` (`struct OrtApi`).
const SLOT_GET_ERROR_MESSAGE: usize = 2;
const SLOT_CREATE_ENV: usize = 3;
const SLOT_CREATE_SESSION: usize = 7;
const SLOT_RUN: usize = 9;
const SLOT_CREATE_SESSION_OPTIONS: usize = 10;
const SLOT_SET_SESSION_LOG_SEVERITY: usize = 22;
const SLOT_SET_GRAPH_OPT_LEVEL: usize = 23;
const SLOT_SET_INTRA_OP_THREADS: usize = 24;
const SLOT_SET_INTER_OP_THREADS: usize = 25;
const SLOT_SESSION_GET_INPUT_COUNT: usize = 30;
const SLOT_SESSION_GET_OUTPUT_COUNT: usize = 31;
const SLOT_SESSION_GET_INPUT_TYPE_INFO: usize = 33;
const SLOT_SESSION_GET_INPUT_NAME: usize = 36;
const SLOT_SESSION_GET_OUTPUT_NAME: usize = 37;
const SLOT_CREATE_TENSOR_WITH_DATA: usize = 49;
const SLOT_GET_TENSOR_MUTABLE_DATA: usize = 51;
const SLOT_CAST_TYPE_INFO_TO_TENSOR_INFO: usize = 55;
const SLOT_GET_DIMENSIONS_COUNT: usize = 61;
const SLOT_GET_DIMENSIONS: usize = 62;
const SLOT_GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
const SLOT_CREATE_CPU_MEMORY_INFO: usize = 69;
const SLOT_ALLOCATOR_FREE: usize = 76;
const SLOT_GET_ALLOCATOR_DEFAULT: usize = 78;
const SLOT_RELEASE_ENV: usize = 92;
const SLOT_RELEASE_STATUS: usize = 93;
const SLOT_RELEASE_MEMORY_INFO: usize = 94;
const SLOT_RELEASE_SESSION: usize = 95;
const SLOT_RELEASE_VALUE: usize = 96;
const SLOT_RELEASE_TYPE_INFO: usize = 98;
const SLOT_RELEASE_TENSOR_SHAPE_INFO: usize = 99;
const SLOT_RELEASE_SESSION_OPTIONS: usize = 100;

struct OrtLib {
    handle: *mut c_void,
    api: *const *const c_void,
    coreml_fn: Option<extern "C" fn(*mut OrtSessionOptions, u32) -> *mut OrtStatus>,
}

impl Drop for OrtLib {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = dlclose(self.handle);
            }
        }
    }
}

impl OrtLib {
    fn load(path: &Path) -> Result<Self> {
        let c_path = CString::new(path.as_os_str().as_encoded_bytes())
            .context("Invalid libonnxruntime path")?;
        let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if handle.is_null() {
            let err = unsafe {
                let ptr = dlerror();
                if ptr.is_null() {
                    "unknown dlopen error".to_owned()
                } else {
                    CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            };
            bail!("Failed to load {}: {err}", path.display());
        }
        let sym = unsafe { dlsym(handle, c"OrtGetApiBase".as_ptr()) };
        if sym.is_null() {
            unsafe {
                let _ = dlclose(handle);
            }
            bail!("Missing OrtGetApiBase symbol in {}", path.display());
        }
        let get_api_base: extern "C" fn() -> *const OrtApiBase = unsafe { transmute(sym) };
        let base = get_api_base();
        if base.is_null() {
            unsafe {
                let _ = dlclose(handle);
            }
            bail!("OrtGetApiBase returned null");
        }
        let api = unsafe { ((*base).get_api)(ORT_API_VERSION_REQUEST) };
        if api.is_null() {
            unsafe {
                let _ = dlclose(handle);
            }
            bail!("ONNX Runtime library does not support API version {ORT_API_VERSION_REQUEST}");
        }
        let coreml_sym = unsafe {
            dlsym(
                handle,
                c"OrtSessionOptionsAppendExecutionProvider_CoreML".as_ptr(),
            )
        };
        let coreml_fn = (!coreml_sym.is_null()).then(|| unsafe {
            transmute::<*mut c_void, extern "C" fn(*mut OrtSessionOptions, u32) -> *mut OrtStatus>(
                coreml_sym,
            )
        });
        Ok(Self {
            handle,
            api,
            coreml_fn,
        })
    }

    #[inline]
    unsafe fn slot(&self, idx: usize) -> *const c_void {
        unsafe { *self.api.add(idx) }
    }

    unsafe fn check(&self, status: *mut OrtStatus, ctx: &str) -> Result<()> {
        if status.is_null() {
            return Ok(());
        }
        let get_msg: extern "C" fn(*const OrtStatus) -> *const c_char =
            unsafe { transmute(self.slot(SLOT_GET_ERROR_MESSAGE)) };
        let release: extern "C" fn(*mut OrtStatus) =
            unsafe { transmute(self.slot(SLOT_RELEASE_STATUS)) };
        let msg = unsafe {
            let p = get_msg(status);
            if p.is_null() {
                "unknown ONNX Runtime error".to_owned()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        release(status);
        bail!("{ctx}: {msg}");
    }
}

pub(crate) struct OrtSessionHandle {
    lib: OrtLib,
    env: *mut OrtEnv,
    opts: *mut OrtSessionOptions,
    session: *mut OrtSession,
    mem_info: *mut OrtMemoryInfo,
    allocator: *mut OrtAllocator,
    input_name: CString,
    output_name: CString,
    input_shape: Vec<i64>,
}

impl Drop for OrtSessionHandle {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_info.is_null() {
                let f: extern "C" fn(*mut OrtMemoryInfo) =
                    transmute(self.lib.slot(SLOT_RELEASE_MEMORY_INFO));
                f(self.mem_info);
            }
            if !self.session.is_null() {
                let f: extern "C" fn(*mut OrtSession) =
                    transmute(self.lib.slot(SLOT_RELEASE_SESSION));
                f(self.session);
            }
            if !self.opts.is_null() {
                let f: extern "C" fn(*mut OrtSessionOptions) =
                    transmute(self.lib.slot(SLOT_RELEASE_SESSION_OPTIONS));
                f(self.opts);
            }
            if !self.env.is_null() {
                let f: extern "C" fn(*mut OrtEnv) = transmute(self.lib.slot(SLOT_RELEASE_ENV));
                f(self.env);
            }
        }
    }
}

impl OrtSessionHandle {
    pub fn open(model_path: &Path, use_coreml: bool, threads: i32) -> Result<Self> {
        let lib_path = ort_library_path()?;
        let lib = OrtLib::load(&lib_path)?;

        let mut env: *mut OrtEnv = ptr::null_mut();
        let mut opts: *mut OrtSessionOptions = ptr::null_mut();
        let mut session: *mut OrtSession = ptr::null_mut();
        let mut mem_info: *mut OrtMemoryInfo = ptr::null_mut();
        let mut allocator: *mut OrtAllocator = ptr::null_mut();

        unsafe {
            let create_env: extern "C" fn(
                c_int,
                *const c_char,
                *mut *mut OrtEnv,
            ) -> *mut OrtStatus = transmute(lib.slot(SLOT_CREATE_ENV));
            lib.check(
                create_env(ORT_LOGGING_LEVEL_ERROR, c"bee-dialogue".as_ptr(), &mut env),
                "CreateEnv",
            )?;

            let create_opts: extern "C" fn(*mut *mut OrtSessionOptions) -> *mut OrtStatus =
                transmute(lib.slot(SLOT_CREATE_SESSION_OPTIONS));
            lib.check(create_opts(&mut opts), "CreateSessionOptions")?;

            let set_log_sev: extern "C" fn(*mut OrtSessionOptions, c_int) -> *mut OrtStatus =
                transmute(lib.slot(SLOT_SET_SESSION_LOG_SEVERITY));
            lib.check(
                set_log_sev(opts, ORT_LOGGING_LEVEL_ERROR),
                "SetSessionLogSeverityLevel",
            )?;

            let set_opt: extern "C" fn(*mut OrtSessionOptions, c_int) -> *mut OrtStatus =
                transmute(lib.slot(SLOT_SET_GRAPH_OPT_LEVEL));
            lib.check(
                set_opt(opts, ORT_ENABLE_ALL),
                "SetSessionGraphOptimizationLevel",
            )?;

            let set_intra: extern "C" fn(*mut OrtSessionOptions, c_int) -> *mut OrtStatus =
                transmute(lib.slot(SLOT_SET_INTRA_OP_THREADS));
            lib.check(set_intra(opts, threads.max(1)), "SetIntraOpNumThreads")?;

            let set_inter: extern "C" fn(*mut OrtSessionOptions, c_int) -> *mut OrtStatus =
                transmute(lib.slot(SLOT_SET_INTER_OP_THREADS));
            lib.check(set_inter(opts, 1), "SetInterOpNumThreads")?;

            if use_coreml {
                if let Some(append_coreml) = lib.coreml_fn {
                    lib.check(append_coreml(opts, 0), "AppendExecutionProvider_CoreML")?;
                } else {
                    bail!("ONNX Runtime library does not expose CoreML Execution Provider");
                }
            }

            let c_model = CString::new(model_path.as_os_str().as_encoded_bytes())
                .context("Invalid model path")?;
            let create_session: extern "C" fn(
                *const OrtEnv,
                *const c_char,
                *const OrtSessionOptions,
                *mut *mut OrtSession,
            ) -> *mut OrtStatus = transmute(lib.slot(SLOT_CREATE_SESSION));
            if let Err(err) = lib.check(
                create_session(env, c_model.as_ptr(), opts, &mut session),
                "CreateSession",
            ) {
                let rel_opts: extern "C" fn(*mut OrtSessionOptions) =
                    transmute(lib.slot(SLOT_RELEASE_SESSION_OPTIONS));
                let rel_env: extern "C" fn(*mut OrtEnv) = transmute(lib.slot(SLOT_RELEASE_ENV));
                rel_opts(opts);
                rel_env(env);
                return Err(err);
            }

            let get_alloc: extern "C" fn(*mut *mut OrtAllocator) -> *mut OrtStatus =
                transmute(lib.slot(SLOT_GET_ALLOCATOR_DEFAULT));
            lib.check(get_alloc(&mut allocator), "GetAllocatorWithDefaultOptions")?;

            let create_cpu_mem: extern "C" fn(
                c_int,
                c_int,
                *mut *mut OrtMemoryInfo,
            ) -> *mut OrtStatus = transmute(lib.slot(SLOT_CREATE_CPU_MEMORY_INFO));
            lib.check(
                create_cpu_mem(ORT_ARENA_ALLOCATOR, ORT_MEM_TYPE_DEFAULT, &mut mem_info),
                "CreateCpuMemoryInfo",
            )?;

            let mut handle = Self {
                lib,
                env,
                opts,
                session,
                mem_info,
                allocator,
                input_name: CString::new("").unwrap(),
                output_name: CString::new("").unwrap(),
                input_shape: Vec::new(),
            };

            let get_in_cnt: extern "C" fn(*const OrtSession, *mut usize) -> *mut OrtStatus =
                transmute(handle.lib.slot(SLOT_SESSION_GET_INPUT_COUNT));
            let get_out_cnt: extern "C" fn(*const OrtSession, *mut usize) -> *mut OrtStatus =
                transmute(handle.lib.slot(SLOT_SESSION_GET_OUTPUT_COUNT));
            let mut in_cnt = 0usize;
            let mut out_cnt = 0usize;
            handle.lib.check(
                get_in_cnt(handle.session, &mut in_cnt),
                "SessionGetInputCount",
            )?;
            handle.lib.check(
                get_out_cnt(handle.session, &mut out_cnt),
                "SessionGetOutputCount",
            )?;
            ensure!(
                in_cnt == 1 && out_cnt == 1,
                "Expected 1 input and 1 output ONNX tensor (got {in_cnt}, {out_cnt})"
            );

            handle.input_name = handle.read_io_name(true, 0)?;
            handle.output_name = handle.read_io_name(false, 0)?;
            handle.input_shape = handle.read_input_shape(0)?;
            Ok(handle)
        }
    }

    unsafe fn read_io_name(&self, is_input: bool, idx: usize) -> Result<CString> {
        let slot = if is_input {
            SLOT_SESSION_GET_INPUT_NAME
        } else {
            SLOT_SESSION_GET_OUTPUT_NAME
        };
        let f: extern "C" fn(
            *const OrtSession,
            usize,
            *mut OrtAllocator,
            *mut *mut c_char,
        ) -> *mut OrtStatus = unsafe { transmute(self.lib.slot(slot)) };
        let free: extern "C" fn(*mut OrtAllocator, *mut c_void) -> *mut OrtStatus =
            unsafe { transmute(self.lib.slot(SLOT_ALLOCATOR_FREE)) };
        let mut raw: *mut c_char = ptr::null_mut();
        unsafe {
            self.lib
                .check(f(self.session, idx, self.allocator, &mut raw), "GetIOName")?;
            let owned = CStr::from_ptr(raw).to_owned();
            let _ = free(self.allocator, raw.cast());
            Ok(owned)
        }
    }

    unsafe fn read_input_shape(&self, idx: usize) -> Result<Vec<i64>> {
        let get_type_info: extern "C" fn(
            *const OrtSession,
            usize,
            *mut *mut OrtTypeInfo,
        ) -> *mut OrtStatus = unsafe { transmute(self.lib.slot(SLOT_SESSION_GET_INPUT_TYPE_INFO)) };
        let cast_tensor: extern "C" fn(
            *const OrtTypeInfo,
            *mut *const OrtTensorTypeAndShapeInfo,
        ) -> *mut OrtStatus =
            unsafe { transmute(self.lib.slot(SLOT_CAST_TYPE_INFO_TO_TENSOR_INFO)) };
        let get_ndim: extern "C" fn(
            *const OrtTensorTypeAndShapeInfo,
            *mut usize,
        ) -> *mut OrtStatus = unsafe { transmute(self.lib.slot(SLOT_GET_DIMENSIONS_COUNT)) };
        let get_dims: extern "C" fn(
            *const OrtTensorTypeAndShapeInfo,
            *mut i64,
            usize,
        ) -> *mut OrtStatus = unsafe { transmute(self.lib.slot(SLOT_GET_DIMENSIONS)) };
        let release_type: extern "C" fn(*mut OrtTypeInfo) =
            unsafe { transmute(self.lib.slot(SLOT_RELEASE_TYPE_INFO)) };

        let mut type_info: *mut OrtTypeInfo = ptr::null_mut();
        unsafe {
            self.lib.check(
                get_type_info(self.session, idx, &mut type_info),
                "SessionGetInputTypeInfo",
            )?;
            let mut tensor_info: *const OrtTensorTypeAndShapeInfo = ptr::null();
            let res = (|| -> Result<Vec<i64>> {
                self.lib.check(
                    cast_tensor(type_info, &mut tensor_info),
                    "CastTypeInfoToTensorInfo",
                )?;
                ensure!(!tensor_info.is_null(), "Model input is not a tensor");
                let mut ndim = 0usize;
                self.lib
                    .check(get_ndim(tensor_info, &mut ndim), "GetDimensionsCount")?;
                let mut dims = vec![0i64; ndim];
                if ndim > 0 {
                    self.lib.check(
                        get_dims(tensor_info, dims.as_mut_ptr(), ndim),
                        "GetDimensions",
                    )?;
                }
                Ok(dims)
            })();
            // `tensor_info` is borrowed from `type_info`; only release `type_info`.
            release_type(type_info);
            res
        }
    }

    pub fn input_shape(&self) -> &[i64] {
        &self.input_shape
    }

    pub fn run_f32(
        &self,
        input_shape: &[i64],
        input_data: &mut [f32],
    ) -> Result<(Vec<i64>, Vec<f32>)> {
        let expected: usize = input_shape
            .iter()
            .try_fold(1usize, |acc, &d| {
                usize::try_from(d).ok().and_then(|v| acc.checked_mul(v))
            })
            .context("Invalid input tensor shape")?;
        ensure!(
            expected == input_data.len(),
            "Input tensor length mismatch: shape expects {expected}, got {}",
            input_data.len()
        );

        unsafe {
            let create_tensor: extern "C" fn(
                *const OrtMemoryInfo,
                *mut c_void,
                usize,
                *const i64,
                usize,
                c_int,
                *mut *mut OrtValue,
            ) -> *mut OrtStatus = transmute(self.lib.slot(SLOT_CREATE_TENSOR_WITH_DATA));
            let run_fn: extern "C" fn(
                *mut OrtSession,
                *const OrtRunOptions,
                *const *const c_char,
                *const *const OrtValue,
                usize,
                *const *const c_char,
                usize,
                *mut *mut OrtValue,
            ) -> *mut OrtStatus = transmute(self.lib.slot(SLOT_RUN));
            let get_shape: extern "C" fn(
                *const OrtValue,
                *mut *mut OrtTensorTypeAndShapeInfo,
            ) -> *mut OrtStatus = transmute(self.lib.slot(SLOT_GET_TENSOR_TYPE_AND_SHAPE));
            let get_ndim: extern "C" fn(
                *const OrtTensorTypeAndShapeInfo,
                *mut usize,
            ) -> *mut OrtStatus = transmute(self.lib.slot(SLOT_GET_DIMENSIONS_COUNT));
            let get_dims: extern "C" fn(
                *const OrtTensorTypeAndShapeInfo,
                *mut i64,
                usize,
            ) -> *mut OrtStatus = transmute(self.lib.slot(SLOT_GET_DIMENSIONS));
            let get_data: extern "C" fn(*mut OrtValue, *mut *mut c_void) -> *mut OrtStatus =
                transmute(self.lib.slot(SLOT_GET_TENSOR_MUTABLE_DATA));
            let rel_val: extern "C" fn(*mut OrtValue) =
                transmute(self.lib.slot(SLOT_RELEASE_VALUE));
            let rel_shape: extern "C" fn(*mut OrtTensorTypeAndShapeInfo) =
                transmute(self.lib.slot(SLOT_RELEASE_TENSOR_SHAPE_INFO));

            let mut in_val: *mut OrtValue = ptr::null_mut();
            self.lib.check(
                create_tensor(
                    self.mem_info,
                    input_data.as_mut_ptr().cast(),
                    std::mem::size_of_val(input_data),
                    input_shape.as_ptr(),
                    input_shape.len(),
                    ORT_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                    &mut in_val,
                ),
                "CreateTensorWithDataAsOrtValue",
            )?;

            let in_names = [self.input_name.as_ptr()];
            let out_names = [self.output_name.as_ptr()];
            let inputs = [in_val as *const OrtValue];
            let mut out_val: *mut OrtValue = ptr::null_mut();
            let run_res = self.lib.check(
                run_fn(
                    self.session,
                    ptr::null(),
                    in_names.as_ptr(),
                    inputs.as_ptr(),
                    1,
                    out_names.as_ptr(),
                    1,
                    &mut out_val,
                ),
                "OrtSession::Run",
            );
            rel_val(in_val);
            run_res?;

            let extract = (|| -> Result<(Vec<i64>, Vec<f32>)> {
                let mut shape_info: *mut OrtTensorTypeAndShapeInfo = ptr::null_mut();
                self.lib
                    .check(get_shape(out_val, &mut shape_info), "GetTensorTypeAndShape")?;
                let dims_res = (|| -> Result<Vec<i64>> {
                    let mut ndim = 0usize;
                    self.lib
                        .check(get_ndim(shape_info, &mut ndim), "GetDimensionsCount")?;
                    let mut dims = vec![0i64; ndim];
                    if ndim > 0 {
                        self.lib.check(
                            get_dims(shape_info, dims.as_mut_ptr(), ndim),
                            "GetDimensions",
                        )?;
                    }
                    Ok(dims)
                })();
                // `GetTensorTypeAndShape` returns an owned handle.
                rel_shape(shape_info);
                let out_dims = dims_res?;
                let count: usize = out_dims
                    .iter()
                    .try_fold(1usize, |acc, &d| {
                        usize::try_from(d).ok().and_then(|v| acc.checked_mul(v))
                    })
                    .context("Invalid output tensor shape")?;
                let mut data_ptr: *mut c_void = ptr::null_mut();
                self.lib
                    .check(get_data(out_val, &mut data_ptr), "GetTensorMutableData")?;
                let slice = std::slice::from_raw_parts(data_ptr.cast::<f32>(), count);
                Ok((out_dims, slice.to_vec()))
            })();
            rel_val(out_val);
            extract
        }
    }
}

fn emit_progress(pct: u32) {
    eprintln!("PROGRESS {}", pct.min(100));
}

fn run_bandit(sess: &OrtSessionHandle, stereo: &[[f32; 2]]) -> Result<Vec<[f32; 2]>> {
    const N_FFT: usize = 2048;
    const HOP: usize = 512;
    const BINS: usize = N_FFT / 2 + 1; // 1025
    const UNCHUNKED_LIMIT: usize = 12 * 48_000;
    const CHUNK_SAMPLES: usize = 8 * 48_000;
    const CHUNK_HOP: usize = 4 * 48_000;

    let n = stereo.len();
    let mut left = Vec::with_capacity(n);
    let mut right = Vec::with_capacity(n);
    let mut max_diff = 0.0_f32;
    for &[l, r] in stereo {
        left.push(l);
        right.push(r);
        max_diff = max_diff.max((l - r).abs());
    }
    let mono_input = max_diff < 1e-5;
    let total_channels = if mono_input { 1usize } else { 2usize };

    let run_channel = |signal: &[f32], ch_idx: usize| -> Result<Vec<f32>> {
        process_bandit_chunked(
            signal,
            CHUNK_SAMPLES,
            CHUNK_HOP,
            UNCHUNKED_LIMIT,
            |chunk, chunk_idx, n_chunks| {
                let stft = stft_centered(chunk, N_FFT, HOP, true);
                let frames = stft.frames;
                let mut input = vec![0.0_f32; frames * BINS * 2];
                for t in 0..frames {
                    for f in 0..BINS {
                        let s_idx = t * BINS + f;
                        let dst = (t * BINS + f) * 2;
                        input[dst] = stft.real[s_idx];
                        input[dst + 1] = stft.imag[s_idx];
                    }
                }
                let in_shape = [1i64, frames as i64, BINS as i64, 2];
                let (out_shape, out_data) = sess.run_f32(&in_shape, &mut input)?;
                ensure!(
                    out_shape == [1, BINS as i64, frames as i64, 2],
                    "Unexpected Bandit v2 output shape: {out_shape:?}, expected [1, {BINS}, {frames}, 2]"
                );
                let mut out_stft = stft;
                for f in 0..BINS {
                    for t in 0..frames {
                        let src = (f * frames + t) * 2;
                        let d_idx = t * BINS + f;
                        out_stft.real[d_idx] = out_data[src];
                        out_stft.imag[d_idx] = out_data[src + 1];
                    }
                }
                let audio = istft_centered(&out_stft, chunk.len(), true);
                let done = ch_idx * n_chunks + chunk_idx + 1;
                let total = total_channels * n_chunks;
                emit_progress(((done * 100) / total) as u32);
                Ok(audio)
            },
        )
    };

    let out_l = run_channel(&left, 0)?;
    let out_r = if mono_input {
        out_l.clone()
    } else {
        run_channel(&right, 1)?
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push([out_l[i].clamp(-1.0, 1.0), out_r[i].clamp(-1.0, 1.0)]);
    }
    Ok(out)
}

fn run_uvr_mdx(sess: &OrtSessionHandle, stereo_48k: &[[f32; 2]]) -> Result<Vec<[f32; 2]>> {
    const UVR_RATE: u32 = 44_100;
    const HOP: usize = 1024;
    let shape = sess.input_shape();
    ensure!(
        shape.len() == 4 && shape[1] == 4 && shape[2] > 0 && shape[3] > 0,
        "Unexpected UVR MDX-Net input shape: {shape:?}"
    );
    let dim_c = shape[1] as usize;
    let dim_f = shape[2] as usize;
    let dim_t = shape[3] as usize;
    let n_fft = dim_f * 2;
    let n_bins = n_fft / 2 + 1;
    let trim = n_fft / 2;
    let chunk_size = HOP * (dim_t - 1);
    ensure!(chunk_size > 2 * trim, "Invalid UVR chunk size {chunk_size}");
    let gen_size = chunk_size - 2 * trim;

    let orig_48k_len = stereo_48k.len();
    let len_44k = ((orig_48k_len as u128 * u128::from(UVR_RATE) + 24_000) / 48_000).max(1) as usize;
    let stereo_44k = resample_stereo(stereo_48k, 48_000, UVR_RATE, len_44k);

    let seg_len = 15 * UVR_RATE as usize;
    let margin = UVR_RATE as usize;
    let mut segments: Vec<(usize, usize)> = Vec::new();
    let actual_seg = seg_len.min(len_44k);
    let actual_margin = margin.min(actual_seg);
    let mut pos = 0usize;
    while pos < len_44k {
        let start = pos.saturating_sub(actual_margin);
        let end = (pos + actual_seg + actual_margin).min(len_44k);
        if start >= end {
            break;
        }
        segments.push((start, end));
        if end == len_44k {
            break;
        }
        pos += actual_seg;
    }

    let mut total_windows = 0usize;
    for &(s, e) in &segments {
        let sl = e - s;
        let pad = (gen_size - sl % gen_size) % gen_size;
        total_windows += (sl + pad) / gen_size;
    }
    total_windows = total_windows.max(1);

    let mut done_windows = 0usize;
    let mut out_44k: Vec<[f32; 2]> = Vec::with_capacity(len_44k);
    for (seg_idx, &(seg_start, seg_end)) in segments.iter().enumerate() {
        let seg = &stereo_44k[seg_start..seg_end];
        let sl = seg.len();
        let pad = (gen_size - sl % gen_size) % gen_size;
        let mut pad_l = vec![0.0_f32; trim + sl + pad + trim];
        let mut pad_r = vec![0.0_f32; trim + sl + pad + trim];
        for (i, &[l, r]) in seg.iter().enumerate() {
            pad_l[trim + i] = l;
            pad_r[trim + i] = r;
        }
        let mut seg_out_l = Vec::with_capacity(sl + pad);
        let mut seg_out_r = Vec::with_capacity(sl + pad);
        let mut offset = 0usize;
        while offset < sl + pad {
            let mut stft_l = stft_centered(&pad_l[offset..offset + chunk_size], n_fft, HOP, false);
            let mut stft_r = stft_centered(&pad_r[offset..offset + chunk_size], n_fft, HOP, false);
            ensure!(
                stft_l.frames == dim_t && stft_l.bins == n_bins,
                "Unexpected UVR STFT shape: frames={} bins={}",
                stft_l.frames,
                stft_l.bins
            );
            let plane = dim_f * dim_t;
            let mut input = vec![0.0_f32; dim_c * plane];
            for f in 0..dim_f {
                for t in 0..dim_t {
                    let s_idx = t * n_bins + f;
                    let d_idx = f * dim_t + t;
                    input[d_idx] = stft_l.real[s_idx];
                    input[plane + d_idx] = stft_l.imag[s_idx];
                    input[2 * plane + d_idx] = stft_r.real[s_idx];
                    input[3 * plane + d_idx] = stft_r.imag[s_idx];
                }
            }
            let in_shape = [1i64, dim_c as i64, dim_f as i64, dim_t as i64];
            let (out_shape, out_data) = sess.run_f32(&in_shape, &mut input)?;
            ensure!(
                out_shape == in_shape,
                "Unexpected UVR output shape: {out_shape:?}, expected {in_shape:?}"
            );
            for f in 0..dim_f {
                for t in 0..dim_t {
                    let s_idx = f * dim_t + t;
                    let d_idx = t * n_bins + f;
                    stft_l.real[d_idx] = out_data[s_idx];
                    stft_l.imag[d_idx] = out_data[plane + s_idx];
                    stft_r.real[d_idx] = out_data[2 * plane + s_idx];
                    stft_r.imag[d_idx] = out_data[3 * plane + s_idx];
                }
            }
            for t in 0..dim_t {
                let nyq = t * n_bins + dim_f;
                stft_l.real[nyq] = 0.0;
                stft_l.imag[nyq] = 0.0;
                stft_r.real[nyq] = 0.0;
                stft_r.imag[nyq] = 0.0;
            }
            let wav_l = istft_centered(&stft_l, chunk_size, false);
            let wav_r = istft_centered(&stft_r, chunk_size, false);
            seg_out_l.extend_from_slice(&wav_l[trim..chunk_size - trim]);
            seg_out_r.extend_from_slice(&wav_r[trim..chunk_size - trim]);
            offset += gen_size;
            done_windows += 1;
            emit_progress(((done_windows * 100) / total_windows) as u32);
        }
        let valid_start = if seg_idx == 0 { 0 } else { actual_margin };
        let valid_end = if seg_idx + 1 == segments.len() {
            sl
        } else {
            sl.saturating_sub(actual_margin)
        };
        for i in valid_start..valid_end {
            out_44k.push([seg_out_l[i].clamp(-1.0, 1.0), seg_out_r[i].clamp(-1.0, 1.0)]);
        }
    }
    Ok(resample_stereo(&out_44k, UVR_RATE, 48_000, orig_48k_len))
}

/// Entrypoint for `rust-video-engine dialogue-worker ...`.
pub fn run_worker(args: &[String]) -> Result<()> {
    let mut model_kind = "auto".to_owned();
    let mut model_path: Option<String> = None;
    let mut input_path: Option<String> = None;
    let mut output_path: Option<String> = None;
    let mut ep = "cpu".to_owned();
    let mut threads: i32 = 4;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--model-kind" => {
                i += 1;
                model_kind = args.get(i).context("Missing --model-kind value")?.clone();
            }
            "--model" => {
                i += 1;
                model_path = Some(args.get(i).context("Missing --model value")?.clone());
            }
            "--input" => {
                i += 1;
                input_path = Some(args.get(i).context("Missing --input value")?.clone());
            }
            "--output" => {
                i += 1;
                output_path = Some(args.get(i).context("Missing --output value")?.clone());
            }
            "--ep" => {
                i += 1;
                ep = args
                    .get(i)
                    .context("Missing --ep value")?
                    .to_ascii_lowercase();
            }
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .context("Missing --threads value")?
                    .parse::<i32>()
                    .context("Invalid --threads value")?;
            }
            other => bail!("Unknown dialogue-worker flag: {other}"),
        }
        i += 1;
    }

    let model = Path::new(model_path.as_deref().context("Missing --model")?);
    let input = Path::new(input_path.as_deref().context("Missing --input")?);
    let output = Path::new(output_path.as_deref().context("Missing --output")?);
    ensure!(
        matches!(ep.as_str(), "cpu" | "coreml"),
        "Unsupported --ep '{ep}'. Expected 'cpu' or 'coreml'"
    );
    let use_coreml = ep == "coreml";

    let stereo = read_stereo_wav_48k(input)?;
    if stereo.is_empty() {
        bail!("Input WAV has zero stereo frames");
    }
    let sess = OrtSessionHandle::open(model, use_coreml, threads)?;
    let kind = if model_kind == "auto" {
        let s = sess.input_shape();
        if s.len() == 4 && s[1] == 4 {
            "vocals"
        } else {
            "bandit"
        }
    } else {
        model_kind.as_str()
    };
    let isolated = match kind {
        "bandit" => run_bandit(&sess, &stereo)?,
        "vocals" => run_uvr_mdx(&sess, &stereo)?,
        other => bail!("Unsupported dialogue model kind '{other}'"),
    };
    write_stereo_wav_48k(output, &isolated)?;
    emit_progress(100);
    Ok(())
}
