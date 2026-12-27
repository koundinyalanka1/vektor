use std::{
    io::{self, Write},
    path::Path,
};
use vektor_core::inspect::{Binding, Symbol, inspect, symbols};

fn report(
    out: &mut impl Write,
    rows: impl Iterator<Item = (Option<u32>, Symbol)>,
) -> io::Result<()> {
    let mut counts = [0usize; 5];
    writeln!(out, "slot,ordinal,name,binding,abi,parameter_words")?;
    for (slot, sym) in rows {
        if let Some(address) = slot {
            write!(out, "0x{address:08x}")?;
        }
        write!(out, ",{},{},", sym.ordinal, sym.name)?;
        let index = match sym.binding {
            Binding::Function(export) => {
                writeln!(out, "function,{:?},{}", export.abi, export.words)?;
                0
            }
            Binding::Data => {
                writeln!(out, "data,,")?;
                1
            }
            Binding::MissingFunction => {
                writeln!(out, "missing_function,,")?;
                2
            }
            Binding::MissingData => {
                writeln!(out, "missing_data,,")?;
                3
            }
            Binding::Reserved => {
                writeln!(out, "reserved,,")?;
                4
            }
        };
        counts[index] += 1;
    }
    let [functions, data, missing_functions, missing_data, reserved] = counts;
    eprintln!(
        "functions={functions} data={data} missing_functions={missing_functions} missing_data={missing_data} reserved={reserved}"
    );
    Ok(())
}

pub fn run(path: Option<&Path>) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if let Some(path) = path {
        let info = inspect(path)?;
        if let Some(cert) = info.certificate {
            eprintln!("title_id={:08x} title={:?}", cert.title_id, cert.name);
        }
        eprintln!(
            "build={:?} entry=0x{:08x} slots={}",
            info.build,
            info.entry,
            info.imports.len()
        );
        report(
            &mut out,
            info.imports.into_iter().map(|(va, sym)| (Some(va), sym)),
        )
    } else {
        report(&mut out, symbols().map(|sym| (None, sym)))
    }
}
