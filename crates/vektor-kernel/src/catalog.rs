//! Public Xbox kernel identifiers for diagnosis without executing a title.
//! The import ABI is cross-checked against NXDK's CC0 xboxkrnl.exe.def.
//! Only the dispatch table and guest data installer determine availability.
use super::{EXPORTS, Export, data};

#[derive(Clone, Copy, Debug)]
pub enum Binding {
    Function(Export),
    Data,
    MissingFunction,
    MissingData,
    Reserved,
}
#[derive(Clone, Copy, Debug)]
pub struct Symbol {
    pub ordinal: u16,
    pub name: &'static str,
    pub binding: Binding,
}

pub fn symbols() -> impl Iterator<Item = Symbol> {
    (1..EXPORTS.len() as u16).map(symbol)
}

pub fn symbol(ordinal: u16) -> Symbol {
    let (name, binding) = if let Some(export) = EXPORTS.get(ordinal as usize).copied().flatten() {
        (export.name, Binding::Function(export))
    } else if let Some((name, item)) = data::lookup(ordinal) {
        let binding = match item {
            data::Data::Missing => Binding::MissingData,
            _ => Binding::Data,
        };
        (name, binding)
    } else if let Some(name) = missing_function(ordinal) {
        (name, Binding::MissingFunction)
    } else {
        ("", Binding::Reserved)
    };
    Symbol {
        ordinal,
        name,
        binding,
    }
}

fn missing_function(ordinal: u16) -> Option<&'static str> {
    Some(match ordinal {
        5 => "DbgBreakPoint",
        6 => "DbgBreakPointWithStatus",
        7 => "DbgLoadImageSymbols",
        8 => "DbgPrint",
        10 => "DbgPrompt",
        11 => "DbgUnLoadImageSymbols",
        12 => "ExAcquireReadWriteLockExclusive",
        13 => "ExAcquireReadWriteLockShared",
        18 => "ExInitializeReadWriteLock",
        25 => "ExReadWriteRefurbInfo",
        26 => "ExRaiseException",
        27 => "ExRaiseStatus",
        28 => "ExReleaseReadWriteLock",
        35 => "FscGetCacheSize",
        36 => "FscInvalidateIdleBlocks",
        37 => "FscSetCacheSize",
        38 => "HalClearSoftwareInterrupt",
        48 => "HalRequestSoftwareInterrupt",
        59 => "IoAllocateIrp",
        60 => "IoBuildAsynchronousFsdRequest",
        61 => "IoBuildDeviceIoControlRequest",
        62 => "IoBuildSynchronousFsdRequest",
        63 => "IoCheckShareAccess",
        65 => "IoCreateDevice",
        66 => "IoCreateFile",
        68 => "IoDeleteDevice",
        72 => "IoFreeIrp",
        73 => "IoInitializeIrp",
        74 => "IoInvalidDeviceRequest",
        75 => "IoQueryFileInformation",
        76 => "IoQueryVolumeInformation",
        77 => "IoQueueThreadIrp",
        78 => "IoRemoveShareAccess",
        79 => "IoSetIoCompletion",
        80 => "IoSetShareAccess",
        81 => "IoStartNextPacket",
        82 => "IoStartNextPacketByKey",
        83 => "IoStartPacket",
        84 => "IoSynchronousDeviceIoControlRequest",
        85 => "IoSynchronousFsdRequest",
        86 => "IofCallDriver",
        87 => "IofCompleteRequest",
        90 => "IoDismountVolume",
        91 => "IoDismountVolumeByName",
        92 => "KeAlertResumeThread",
        93 => "KeAlertThread",
        94 => "KeBoostPriorityThread",
        95 => "KeBugCheck",
        96 => "KeBugCheckEx",
        105 => "KeInitializeApc",
        106 => "KeInitializeDeviceQueue",
        111 => "KeInitializeQueue",
        114 => "KeInsertByKeyDeviceQueue",
        115 => "KeInsertDeviceQueue",
        116 => "KeInsertHeadQueue",
        117 => "KeInsertQueue",
        118 => "KeInsertQueueApc",
        124 => "KeQueryBasePriorityThread",
        130 => "KeRaiseIrqlToSynchLevel",
        133 => "KeRemoveByKeyDeviceQueue",
        134 => "KeRemoveDeviceQueue",
        135 => "KeRemoveEntryDeviceQueue",
        136 => "KeRemoveQueue",
        139 => "KeRestoreFloatingPointState",
        140 => "KeResumeThread",
        141 => "KeRundownQueue",
        142 => "KeSaveFloatingPointState",
        143 => "KeSetBasePriorityThread",
        144 => "KeSetDisableBoostThread",
        146 => "KeSetEventBoostPriority",
        147 => "KeSetPriorityProcess",
        148 => "KeSetPriorityThread",
        151 => "KeStallExecutionProcessor",
        152 => "KeSuspendThread",
        153 => "KeSynchronizeExecution",
        155 => "KeTestAlertThread",
        163 => "KiUnlockDispatcherDatabase",
        175 => "MmLockUnlockBufferPages",
        176 => "MmLockUnlockPhysicalPage",
        177 => "MmMapIoSpace",
        178 => "MmPersistContiguousMemory",
        182 => "MmSetAddressProtect",
        183 => "MmUnmapIoSpace",
        188 => "NtCreateDirectoryObject",
        191 => "NtCreateIoCompletion",
        195 => "NtDeleteFile",
        197 => "NtDuplicateObject",
        200 => "NtFsControlFile",
        212 => "NtQueryIoCompletion",
        220 => "NtReadFileScatter",
        223 => "NtRemoveIoCompletion",
        227 => "NtSetIoCompletion",
        228 => "NtSetSystemTime",
        231 => "NtSuspendThread",
        232 => "NtUserIoApcDispatcher",
        237 => "NtWriteFileGather",
        239 => "ObCreateObject",
        241 => "ObInsertObject",
        242 => "ObMakeTemporaryObject",
        243 => "ObOpenObjectByName",
        244 => "ObOpenObjectByPointer",
        246 => "ObReferenceObjectByHandle",
        247 => "ObReferenceObjectByName",
        248 => "ObReferenceObjectByPointer",
        250 => "ObfDereferenceObject",
        251 => "ObfReferenceObject",
        252 => "PhyGetLinkState",
        253 => "PhyInitialize",
        257 => "PsSetCreateThreadNotifyRoutine",
        264 => "RtlAssert",
        265 => "RtlCaptureContext",
        266 => "RtlCaptureStackBackTrace",
        288 => "RtlGetCallersAddress",
        302 => "RtlRaiseException",
        303 => "RtlRaiseStatus",
        312 => "RtlUnwind",
        319 => "RtlWalkFrameChain",
        338 => "XcRC4Key",
        339 => "XcRC4Crypt",
        340 => "XcHMAC",
        341 => "XcPKEncPublic",
        342 => "XcPKDecPrivate",
        343 => "XcPKGetKeyLen",
        344 => "XcVerifyPKCS1Signature",
        345 => "XcModExp",
        346 => "XcDESKeyParity",
        347 => "XcKeyTable",
        348 => "XcBlockCrypt",
        349 => "XcBlockCryptCBC",
        350 => "XcCryptService",
        351 => "XcUpdateCrypto",
        352 => "RtlRip",
        358 => "HalIsResetOrShutdownPending",
        359 => "IoMarkIrpMustComplete",
        360 => "HalInitiateShutdown",
        361 => "RtlSnprintf",
        362 => "RtlSprintf",
        363 => "RtlVsnprintf",
        364 => "RtlVsprintf",
        365 => "HalEnableSecureTrayEject",
        374 => "MmDbgAllocateMemory",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_identifier_has_one_source() {
        let mut names = std::collections::BTreeSet::new();
        assert_eq!(symbols().count(), 374);
        for sym in symbols() {
            let n = sym.ordinal;
            let sources = [
                EXPORTS[n as usize].is_some(),
                data::lookup(n).is_some(),
                missing_function(n).is_some(),
            ];
            if (367..=373).contains(&n) {
                assert!(matches!(sym.binding, Binding::Reserved));
                assert_eq!(sources, [false; 3]);
            } else {
                assert_eq!(sources.into_iter().filter(|b| *b).count(), 1, "ordinal {n}");
                assert!(!sym.name.is_empty() && names.insert(sym.name));
            }
        }
    }
}
