//! IA-32 FXSAVE layout. The abridged tag mask uses physical slot order,
//! but the ten-byte registers in the image start at logical ST(0).
use super::{Bus, Extended, Fault, GuestResult, NumericState, read};

impl NumericState {
    pub(super) fn fxsave(&self, bus: &mut impl Bus, va: u32) -> GuestResult<()> {
        // Bytes 464..512 are explicitly reserved for guest software.
        let mut data = [0; 464];
        data[..2].copy_from_slice(&self.control.to_le_bytes());
        data[2..4].copy_from_slice(&self.status_word().to_le_bytes());
        data[4] = self.valid;
        data[24..28].copy_from_slice(&self.mxcsr.to_le_bytes());
        data[28..32].copy_from_slice(&0xffbfu32.to_le_bytes());
        for (i, xmm) in self.xmm.iter().enumerate() {
            let off = 32 + i * 16;
            let slot = (i + self.top as usize) & 7;
            data[off..off + 10].copy_from_slice(&self.slots[slot].bytes());
            data[off + 128..off + 144].copy_from_slice(xmm.map(u32::to_le_bytes).as_flattened());
        }
        bus.write_bytes(va, &data)
    }
    pub(super) fn fxrstor(&mut self, bus: &impl Bus, va: u32) -> GuestResult<()> {
        let data = read::<464>(bus, va)?;
        let mxcsr = u32::from_le_bytes(data[24..28].try_into().unwrap());
        if mxcsr & !0xffbf != 0 {
            return Err(Fault::Unsupported("reserved MXCSR bits"));
        }
        let status = u16::from_le_bytes([data[2], data[3]]);
        self.control = u16::from_le_bytes([data[0], data[1]]);
        self.top = ((status >> 11) & 7) as u8;
        self.status = status & !0x3800;
        self.valid = data[4];
        self.mxcsr = mxcsr;
        for (i, xmm) in self.xmm.iter_mut().enumerate() {
            let off = 32 + i * 16;
            let slot = (i + self.top as usize) & 7;
            self.slots[slot] = Extended::from_bytes(data[off..off + 10].try_into().unwrap());
            for (lane, bytes) in xmm
                .iter_mut()
                .zip(data[off + 128..off + 144].chunks_exact(4))
            {
                *lane = u32::from_le_bytes(bytes.try_into().unwrap());
            }
        }
        self.mmx =
            self.valid == 255 && self.top == 0 && self.slots.iter().any(|x| x.sign_exp == 0xffff);
        Ok(())
    }
}
