//! Vektor's portable little-endian checkpoint primitives. The owner of
//! each collection supplies its limit before a decoder can allocate.
use std::fmt;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateError {
    Corrupt,
    Version,
    Content,
    Configuration,
    FloatingPoint,
    Dsp,
    Media,
    Capacity,
    Faulted,
}
impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Corrupt => "truncated or invalid Vektor state",
            Self::Version => "unsupported Vektor state format",
            Self::Content => "state belongs to a different executable",
            Self::Dsp => "state uses a different audio DSP mode",
            Self::FloatingPoint => "state uses a different x87 arithmetic mode",
            Self::Configuration => "state uses a different RAM size",
            Self::Media => "cannot reopen a saved guest file",
            Self::Capacity => "state exceeds the configured checkpoint limit",
            Self::Faulted => "cannot save a faulted machine",
        })
    }
}
impl std::error::Error for StateError {}
pub type StateResult<T> = Result<T, StateError>;
pub trait Snapshot: Sized {
    fn encode(&self, out: &mut Vec<u8>);
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self>;
}

pub struct Decoder<'a> {
    bytes: &'a [u8],
    version: u32,
}
impl<'a> Decoder<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self::with_version(bytes, u32::MAX)
    }
    pub fn with_version(bytes: &'a [u8], version: u32) -> Self {
        Self { bytes, version }
    }
    pub fn version(&self) -> u32 {
        self.version
    }
    pub fn take(&mut self, len: usize) -> StateResult<&'a [u8]> {
        let (head, tail) = self
            .bytes
            .split_at_checked(len)
            .ok_or(StateError::Corrupt)?;
        self.bytes = tail;
        Ok(head)
    }
    pub fn read<T: Snapshot>(&mut self) -> StateResult<T> {
        T::decode(self)
    }
    pub fn count(&mut self, max: usize) -> StateResult<usize> {
        let n = self.read::<u32>()? as usize;
        if n > max {
            return Err(StateError::Corrupt);
        }
        Ok(n)
    }
    pub fn blob(&mut self, max: usize) -> StateResult<&'a [u8]> {
        let n = self.count(max)?;
        self.take(n)
    }
    pub fn finish(self) -> StateResult<()> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(StateError::Corrupt)
        }
    }
}
pub fn put_blob(out: &mut Vec<u8>, data: &[u8]) {
    (data.len() as u32).encode(out);
    out.extend_from_slice(data);
}
macro_rules! scalar {
    ($($t:ty),+) => {$(
        impl Snapshot for $t {
            fn encode(&self,out:&mut Vec<u8>){out.extend_from_slice(&self.to_le_bytes());}
            fn decode(input:&mut Decoder<'_>)->StateResult<Self>{
                Ok(Self::from_le_bytes(input.take(size_of::<Self>())?.try_into().unwrap()))
            }
        }
    )+}
}
scalar!(u8, u16, u32, u64, i16, i32, i64, f32, f64);
impl Snapshot for bool {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        match input.read::<u8>()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(StateError::Corrupt),
        }
    }
}
impl<T: Snapshot> Snapshot for Option<T> {
    fn encode(&self, out: &mut Vec<u8>) {
        self.is_some().encode(out);
        if let Some(value) = self {
            value.encode(out)
        }
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        if input.read()? {
            Ok(Some(input.read()?))
        } else {
            Ok(None)
        }
    }
}
impl<T: Snapshot, const N: usize> Snapshot for [T; N] {
    fn encode(&self, out: &mut Vec<u8>) {
        for v in self {
            v.encode(out);
        }
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        let mut v = Vec::with_capacity(N);
        for _ in 0..N {
            v.push(T::decode(input)?);
        }
        v.try_into().map_err(|_| StateError::Corrupt)
    }
}

// usize is used only for bounded in-memory indices. Wire width is always 64 bits.
impl Snapshot for usize {
    fn encode(&self, out: &mut Vec<u8>) {
        (*self as u64).encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        usize::try_from(input.read::<u64>()?).map_err(|_| StateError::Corrupt)
    }
}
/// Small register and vertex lists. Larger resources have distinct limits.
impl<T: Snapshot> Snapshot for Vec<T> {
    fn encode(&self, out: &mut Vec<u8>) {
        (self.len() as u32).encode(out);
        for v in self {
            v.encode(out);
        }
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        let count = input.count(4096)?;
        (0..count).map(|_| input.read()).collect()
    }
}
impl Snapshot for Box<[u32]> {
    fn encode(&self, out: &mut Vec<u8>) {
        (self.len() as u32).encode(out);
        for word in self {
            word.encode(out);
        }
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        let len = input.count(0x40000)?;
        Ok(input
            .take(len * 4)?
            .chunks_exact(4)
            .map(|v| u32::from_le_bytes(v.try_into().unwrap()))
            .collect())
    }
}

/// List fields in wire order. Adding a field without updating the codec
/// makes the struct initializer fail to compile. Check private invariants
/// before exposing the result to the rest of the emulator.
#[macro_export]
macro_rules! state_fields {
    ($name:ident { $($field:ident),+ $(,)? } $(, |$v:ident| $valid:expr)? ) => {
        impl $crate::snapshot::Snapshot for $name {
            fn encode(&self,out:&mut Vec<u8>) {
                $($crate::snapshot::Snapshot::encode(&self.$field,out);)+
            }
            fn decode(input:&mut $crate::snapshot::Decoder<'_>)->$crate::snapshot::StateResult<Self>{
                let value=Self{$($field:input.read()?),+};
                $(let $v=&value;
                  if !($valid){return Err($crate::snapshot::StateError::Corrupt);})?
                Ok(value)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_scalars_and_bounds() {
        let mut v = vec![];
        Some([0x0102u16, 0x0304]).encode(&mut v);
        assert_eq!(v, [1, 2, 1, 4, 3]);
        for n in 0..v.len() {
            assert!(Decoder::new(&v[..n]).read::<Option<[u16; 2]>>().is_err());
        }
        assert!(Decoder::new(&[2]).read::<bool>().is_err());
        assert!(Decoder::new(&[255; 4]).blob(256).is_err());
        assert!(Decoder::new(&[0]).finish().is_err());
    }
}
