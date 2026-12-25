//! Media Foundation's functions, looked up when they're first called.
//!
//! Use these instead of the ones in the `windows` crate. Those add Media Foundation's DLLs to the
//! list of what the app needs to start, but the "N" editions of Windows don't come with them.
//! There, Windows refuses to start the app, even if it never plays a video. With the functions
//! below, it starts, and they return an error.

#![allow(non_snake_case)]

use {
    std::{
        ffi::c_void,
        mem::transmute,
        ptr::null_mut,
        sync::OnceLock,
    },
    windows::{
        core::{w, Param, Result, Type, HRESULT, PCSTR, PCWSTR},
        Win32::{
            Foundation::HMODULE,
            Media::MediaFoundation::{
                IMFActivate, IMFAttributes, IMFByteStream, IMFDXGIDeviceManager, IMFMediaBuffer,
                IMFMediaSource, IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader,
            },
            System::{Com::IStream, LibraryLoader::GetProcAddress},
        },
    },
};

/// Declares a function of a DLL, like `windows::core::link!`. But this one is only looked up
/// when it's first called, and if that fails, calling it returns the reason.
macro_rules! link {
    ($dll:literal fn $name:ident($($arg:ident: $arg_type:ty),*)) => {
        unsafe fn $name($($arg: $arg_type),*) -> HRESULT {
            type Function = unsafe extern "system" fn($($arg_type),*) -> HRESULT;
            static FUNCTION: OnceLock<std::result::Result<Function, HRESULT>> = OnceLock::new();

            let function = FUNCTION.get_or_init(|| {
                let name = PCSTR(concat!(stringify!($name), "\0").as_ptr());
                find_function(w!($dll), name).map(|f| transmute::<AnyFunction, Function>(f))
            });
            match function {
                Ok(function) => function($($arg),*),
                Err(error) => *error,
            }
        }
    };
}

type AnyFunction = unsafe extern "system" fn() -> isize;

unsafe fn find_function(dll: PCWSTR, name: PCSTR) -> std::result::Result<AnyFunction, HRESULT> {
    windows::core::link!("kernel32.dll" "system" fn LoadLibraryExW(name: PCWSTR, file: *mut c_void, flags: u32) -> HMODULE);
    /// Only looks in Windows' own folder, not in the app's or the current one.
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

    // The DLL stays loaded, because its functions are kept.
    let module = LoadLibraryExW(dll, null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
    if module.is_invalid() {
        return Err(HRESULT::from_thread());
    }
    GetProcAddress(module, name).ok_or_else(HRESULT::from_thread)
}

pub unsafe fn MFCreateAttributes(attributes: *mut Option<IMFAttributes>, initial_size: u32) -> Result<()> {
    link!("mfplat.dll" fn MFCreateAttributes(attributes: *mut *mut c_void, initial_size: u32));
    MFCreateAttributes(attributes as _, initial_size).ok()
}

pub unsafe fn MFCreateDXGIDeviceManager(reset_token: *mut u32, manager: *mut Option<IMFDXGIDeviceManager>) -> Result<()> {
    link!("mfplat.dll" fn MFCreateDXGIDeviceManager(reset_token: *mut u32, manager: *mut *mut c_void));
    MFCreateDXGIDeviceManager(reset_token, manager as _).ok()
}

pub unsafe fn MFCreateMFByteStreamOnStream<P0>(stream: P0) -> Result<IMFByteStream>
where
    P0: Param<IStream>,
{
    link!("mfplat.dll" fn MFCreateMFByteStreamOnStream(stream: *mut c_void, byte_stream: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateMFByteStreamOnStream(stream.param().abi(), &mut result).and_then(|| Type::from_abi(result))
}

pub unsafe fn MFCreateMediaType() -> Result<IMFMediaType> {
    link!("mfplat.dll" fn MFCreateMediaType(media_type: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateMediaType(&mut result).and_then(|| Type::from_abi(result))
}

pub unsafe fn MFCreateMemoryBuffer(max_length: u32) -> Result<IMFMediaBuffer> {
    link!("mfplat.dll" fn MFCreateMemoryBuffer(max_length: u32, buffer: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateMemoryBuffer(max_length, &mut result).and_then(|| Type::from_abi(result))
}

pub unsafe fn MFCreateSample() -> Result<IMFSample> {
    link!("mfplat.dll" fn MFCreateSample(sample: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateSample(&mut result).and_then(|| Type::from_abi(result))
}

pub unsafe fn MFCreateSinkWriterFromURL<P0, P1, P2>(url: P0, byte_stream: P1, attributes: P2) -> Result<IMFSinkWriter>
where
    P0: Param<PCWSTR>,
    P1: Param<IMFByteStream>,
    P2: Param<IMFAttributes>,
{
    link!("mfreadwrite.dll" fn MFCreateSinkWriterFromURL(url: PCWSTR, byte_stream: *mut c_void, attributes: *mut c_void, writer: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateSinkWriterFromURL(url.param().abi(), byte_stream.param().abi(), attributes.param().abi(), &mut result)
        .and_then(|| Type::from_abi(result))
}

pub unsafe fn MFCreateSourceReaderFromByteStream<P0, P1>(byte_stream: P0, attributes: P1) -> Result<IMFSourceReader>
where
    P0: Param<IMFByteStream>,
    P1: Param<IMFAttributes>,
{
    link!("mfreadwrite.dll" fn MFCreateSourceReaderFromByteStream(byte_stream: *mut c_void, attributes: *mut c_void, reader: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateSourceReaderFromByteStream(byte_stream.param().abi(), attributes.param().abi(), &mut result)
        .and_then(|| Type::from_abi(result))
}

pub unsafe fn MFCreateSourceReaderFromMediaSource<P0, P1>(source: P0, attributes: P1) -> Result<IMFSourceReader>
where
    P0: Param<IMFMediaSource>,
    P1: Param<IMFAttributes>,
{
    link!("mfreadwrite.dll" fn MFCreateSourceReaderFromMediaSource(source: *mut c_void, attributes: *mut c_void, reader: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateSourceReaderFromMediaSource(source.param().abi(), attributes.param().abi(), &mut result)
        .and_then(|| Type::from_abi(result))
}

pub unsafe fn MFCreateSourceReaderFromURL<P0, P1>(url: P0, attributes: P1) -> Result<IMFSourceReader>
where
    P0: Param<PCWSTR>,
    P1: Param<IMFAttributes>,
{
    link!("mfreadwrite.dll" fn MFCreateSourceReaderFromURL(url: PCWSTR, attributes: *mut c_void, reader: *mut *mut c_void));
    let mut result = null_mut();
    MFCreateSourceReaderFromURL(url.param().abi(), attributes.param().abi(), &mut result)
        .and_then(|| Type::from_abi(result))
}

pub unsafe fn MFEnumDeviceSources<P0>(attributes: P0, sources: *mut *mut Option<IMFActivate>, count: *mut u32) -> Result<()>
where
    P0: Param<IMFAttributes>,
{
    link!("mf.dll" fn MFEnumDeviceSources(attributes: *mut c_void, sources: *mut *mut *mut c_void, count: *mut u32));
    MFEnumDeviceSources(attributes.param().abi(), sources as _, count).ok()
}

pub unsafe fn MFShutdown() -> Result<()> {
    link!("mfplat.dll" fn MFShutdown());
    MFShutdown().ok()
}

pub unsafe fn MFStartup(version: u32, flags: u32) -> Result<()> {
    link!("mfplat.dll" fn MFStartup(version: u32, flags: u32));
    MFStartup(version, flags).ok()
}
