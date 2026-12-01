use super::*;
use libffi::middle::{Arg, Cif, CodePtr, Ret, Type};
use std::ffi::c_void;

impl ReturnType {
    fn ffi_type(self) -> Type {
        match self {
            Self::Void => Type::void(),
            Self::I8 => Type::i8(),
            Self::U8 => Type::u8(),
            Self::I16 => Type::i16(),
            Self::U16 => Type::u16(),
            Self::I32 => Type::i32(),
            Self::U32 => Type::u32(),
            Self::I64 => Type::i64(),
            Self::U64 => Type::u64(),
            Self::F32 => Type::f32(),
            Self::F64 => Type::f64(),
        }
    }
}
impl OwnedArg {
    fn ffi_type(&self) -> Type {
        match self {
            Self::I8(_) => Type::i8(),
            Self::U8(_) => Type::u8(),
            Self::I16(_) => Type::i16(),
            Self::U16(_) => Type::u16(),
            Self::I32(_) => Type::i32(),
            Self::U32(_) => Type::u32(),
            Self::I64(_) => Type::i64(),
            Self::U64(_) => Type::u64(),
            Self::F32(_) => Type::f32(),
            Self::F64(_) => Type::f64(),
            _ => Type::pointer(),
        }
    }
    fn arg<'a>(&'a self, pointer: &'a *mut c_void) -> Arg<'a> {
        match self {
            Self::I8(v) => Arg::new(v),
            Self::U8(v) => Arg::new(v),
            Self::I16(v) => Arg::new(v),
            Self::U16(v) => Arg::new(v),
            Self::I32(v) => Arg::new(v),
            Self::U32(v) => Arg::new(v),
            Self::I64(v) => Arg::new(v),
            Self::U64(v) => Arg::new(v),
            Self::F32(v) => Arg::new(v),
            Self::F64(v) => Arg::new(v),
            _ => Arg::new(pointer),
        }
    }
}
pub(super) fn call(
    library: &libloading::Library,
    entry: &str,
    spec: &CallSpec,
) -> Result<CallResult> {
    let mut storage = spec.prepare()?;
    // Only these call-owned allocations can become pointers. The protocol contains no addresses.
    let pointers: Vec<*mut c_void> = storage
        .iter_mut()
        .map(|v| match v {
            OwnedArg::Bytes(v) => v.as_mut_ptr().cast(),
            OwnedArg::Wide(v) => v.as_mut_ptr().cast(),
            _ => std::ptr::null_mut(),
        })
        .collect();
    let args: Vec<_> = storage
        .iter()
        .zip(&pointers)
        .map(|(v, p)| v.arg(p))
        .collect();
    let cif = Cif::try_new_with_abi(
        storage.iter().map(OwnedArg::ffi_type),
        spec.return_type.ffi_type(),
        libffi::raw::ffi_abi_FFI_WIN64,
    )
    .map_err(|e| invalid(format!("Win64 C call interface: {e:?}")))?;
    // The caller supplies the exact C prototype. Neither libffi nor PE exports can verify it.
    // Library, CIF, pointer slots and argument backing storage all outlive this synchronous call.
    let value = unsafe {
        let symbol: libloading::Symbol<unsafe extern "C" fn()> = library
            .get(entry.as_bytes())
            .map_err(|e| ce_core::Error::Script(format!("export {entry:?}: {e}")))?;
        let code = CodePtr(*symbol as *mut c_void);
        // libffi may write a full machine word for narrow integer returns. Keep a
        // zero-initialized, register-sized/aligned slot, including for f32.
        #[repr(C, align(8))]
        struct Slot([u8; 8]);
        let mut slot = Slot([0; 8]);
        if spec.return_type == ReturnType::Void {
            cif.call_return_into(code, &args, Ret::void());
        } else {
            cif.call_return_into(code, &args, Ret::new(&mut slot));
        }
        macro_rules! result {
            ($ty:ty) => {
                Some(
                    <$ty>::from_le_bytes(slot.0[..std::mem::size_of::<$ty>()].try_into().unwrap())
                        .to_string(),
                )
            };
        }
        match spec.return_type {
            ReturnType::Void => None,
            ReturnType::I8 => result!(i8),
            ReturnType::U8 => result!(u8),
            ReturnType::I16 => result!(i16),
            ReturnType::U16 => result!(u16),
            ReturnType::I32 => result!(i32),
            ReturnType::U32 => result!(u32),
            ReturnType::I64 => result!(i64),
            ReturnType::U64 => result!(u64),
            ReturnType::F32 => result!(f32),
            ReturnType::F64 => result!(f64),
        }
    };
    let buffers = spec
        .args
        .iter()
        .zip(&storage)
        .enumerate()
        .filter_map(|(index, (arg, stored))| {
            if let (
                CallArg::Buffer {
                    direction: BufferDirection::Out | BufferDirection::Inout,
                    size,
                    ..
                },
                OwnedArg::Bytes(bytes),
            ) = (arg, stored)
            {
                Some(OutputBuffer {
                    index,
                    hex: bytes[..*size].iter().map(|b| format!("{b:02x}")).collect(),
                })
            } else {
                None
            }
        })
        .collect();
    Ok(CallResult {
        return_value: CallValue {
            ty: spec.return_type,
            value,
        },
        buffers,
    })
}
