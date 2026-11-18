//! TrueType bytecode disassembly: a port of ufo-extractor's `InstructionStream`
//! (extractor/stream.py), producing fontTools ("ttx") or VTT assembly.

use std::sync::LazyLock;

use read_fonts::types::Tag;
use read_fonts::{FontRef, TableProvider};

use crate::Error;
use crate::buf::{LONGEST_INT, write_int};
use crate::plist::{Dict, Value};

/// (opcode, mnemonic, argBits, descriptive name), as in fontTools' ttProgram.
const STREAM_INSTRUCTIONS: &[(u8, &str, u8, &str)] = &[
    (0x40, "NPUSHB", 0, "PushNBytes"),
    (0x41, "NPUSHW", 0, "PushNWords"),
    (0xb0, "PUSHB", 3, "PushBytes"),
    (0xb8, "PUSHW", 3, "PushWords"),
];

const INSTRUCTIONS: &[(u8, &str, u8, &str)] = &[
    (0x7f, "AA", 0, "AdjustAngle"),
    (0x64, "ABS", 0, "Absolute"),
    (0x60, "ADD", 0, "Add"),
    (0x27, "ALIGNPTS", 0, "AlignPts"),
    (0x3c, "ALIGNRP", 0, "AlignRelativePt"),
    (0x5a, "AND", 0, "LogicalAnd"),
    (0x2b, "CALL", 0, "CallFunction"),
    (0x67, "CEILING", 0, "Ceiling"),
    (0x25, "CINDEX", 0, "CopyXToTopStack"),
    (0x22, "CLEAR", 0, "ClearStack"),
    (0x4f, "DEBUG", 0, "DebugCall"),
    (0x73, "DELTAC1", 0, "DeltaExceptionC1"),
    (0x74, "DELTAC2", 0, "DeltaExceptionC2"),
    (0x75, "DELTAC3", 0, "DeltaExceptionC3"),
    (0x5d, "DELTAP1", 0, "DeltaExceptionP1"),
    (0x71, "DELTAP2", 0, "DeltaExceptionP2"),
    (0x72, "DELTAP3", 0, "DeltaExceptionP3"),
    (0x24, "DEPTH", 0, "GetDepthStack"),
    (0x62, "DIV", 0, "Divide"),
    (0x20, "DUP", 0, "DuplicateTopStack"),
    (0x59, "EIF", 0, "EndIf"),
    (0x1b, "ELSE", 0, "Else"),
    (0x2d, "ENDF", 0, "EndFunctionDefinition"),
    (0x54, "EQ", 0, "Equal"),
    (0x57, "EVEN", 0, "Even"),
    (0x2c, "FDEF", 0, "FunctionDefinition"),
    (0x4e, "FLIPOFF", 0, "SetAutoFlipOff"),
    (0x4d, "FLIPON", 0, "SetAutoFlipOn"),
    (0x80, "FLIPPT", 0, "FlipPoint"),
    (0x82, "FLIPRGOFF", 0, "FlipRangeOff"),
    (0x81, "FLIPRGON", 0, "FlipRangeOn"),
    (0x66, "FLOOR", 0, "Floor"),
    (0x46, "GC", 1, "GetCoordOnPVector"),
    (0x88, "GETINFO", 0, "GetInfo"),
    (0x91, "GETVARIATION", 0, "GetVariation"),
    (0x0d, "GFV", 0, "GetFVector"),
    (0x0c, "GPV", 0, "GetPVector"),
    (0x52, "GT", 0, "GreaterThan"),
    (0x53, "GTEQ", 0, "GreaterThanOrEqual"),
    (0x89, "IDEF", 0, "InstructionDefinition"),
    (0x58, "IF", 0, "If"),
    (0x8e, "INSTCTRL", 0, "SetInstrExecControl"),
    (0x39, "IP", 0, "InterpolatePts"),
    (0x0f, "ISECT", 0, "MovePtToIntersect"),
    (0x30, "IUP", 1, "InterpolateUntPts"),
    (0x1c, "JMPR", 0, "Jump"),
    (0x79, "JROF", 0, "JumpRelativeOnFalse"),
    (0x78, "JROT", 0, "JumpRelativeOnTrue"),
    (0x2a, "LOOPCALL", 0, "LoopAndCallFunction"),
    (0x50, "LT", 0, "LessThan"),
    (0x51, "LTEQ", 0, "LessThenOrEqual"),
    (0x8b, "MAX", 0, "Maximum"),
    (0x49, "MD", 1, "MeasureDistance"),
    (0x2e, "MDAP", 1, "MoveDirectAbsPt"),
    (0xc0, "MDRP", 5, "MoveDirectRelPt"),
    (0x3e, "MIAP", 1, "MoveIndirectAbsPt"),
    (0x8c, "MIN", 0, "Minimum"),
    (0x26, "MINDEX", 0, "MoveXToTopStack"),
    (0xe0, "MIRP", 5, "MoveIndirectRelPt"),
    (0x4b, "MPPEM", 0, "MeasurePixelPerEm"),
    (0x4c, "MPS", 0, "MeasurePointSize"),
    (0x3a, "MSIRP", 1, "MoveStackIndirRelPt"),
    (0x63, "MUL", 0, "Multiply"),
    (0x65, "NEG", 0, "Negate"),
    (0x55, "NEQ", 0, "NotEqual"),
    (0x5c, "NOT", 0, "LogicalNot"),
    (0x6c, "NROUND", 2, "NoRound"),
    (0x56, "ODD", 0, "Odd"),
    (0x5b, "OR", 0, "LogicalOr"),
    (0x21, "POP", 0, "PopTopStack"),
    (0x45, "RCVT", 0, "ReadCVT"),
    (0x7d, "RDTG", 0, "RoundDownToGrid"),
    (0x7a, "ROFF", 0, "RoundOff"),
    (0x8a, "ROLL", 0, "RollTopThreeStack"),
    (0x68, "ROUND", 2, "Round"),
    (0x43, "RS", 0, "ReadStore"),
    (0x3d, "RTDG", 0, "RoundToDoubleGrid"),
    (0x18, "RTG", 0, "RoundToGrid"),
    (0x19, "RTHG", 0, "RoundToHalfGrid"),
    (0x7c, "RUTG", 0, "RoundUpToGrid"),
    (0x77, "S45ROUND", 0, "SuperRound45Degrees"),
    (0x7e, "SANGW", 0, "SetAngleWeight"),
    (0x85, "SCANCTRL", 0, "ScanConversionControl"),
    (0x8d, "SCANTYPE", 0, "ScanType"),
    (0x48, "SCFS", 0, "SetCoordFromStackFP"),
    (0x1d, "SCVTCI", 0, "SetCVTCutIn"),
    (0x5e, "SDB", 0, "SetDeltaBaseInGState"),
    (0x86, "SDPVTL", 1, "SetDualPVectorToLine"),
    (0x5f, "SDS", 0, "SetDeltaShiftInGState"),
    (0x0b, "SFVFS", 0, "SetFVectorFromStack"),
    (0x04, "SFVTCA", 1, "SetFVectorToAxis"),
    (0x08, "SFVTL", 1, "SetFVectorToLine"),
    (0x0e, "SFVTPV", 0, "SetFVectorToPVector"),
    (0x34, "SHC", 1, "ShiftContourByLastPt"),
    (0x32, "SHP", 1, "ShiftPointByLastPoint"),
    (0x38, "SHPIX", 0, "ShiftZoneByPixel"),
    (0x36, "SHZ", 1, "ShiftZoneByLastPoint"),
    (0x17, "SLOOP", 0, "SetLoopVariable"),
    (0x1a, "SMD", 0, "SetMinimumDistance"),
    (0x0a, "SPVFS", 0, "SetPVectorFromStack"),
    (0x02, "SPVTCA", 1, "SetPVectorToAxis"),
    (0x06, "SPVTL", 1, "SetPVectorToLine"),
    (0x76, "SROUND", 0, "SuperRound"),
    (0x10, "SRP0", 0, "SetRefPoint0"),
    (0x11, "SRP1", 0, "SetRefPoint1"),
    (0x12, "SRP2", 0, "SetRefPoint2"),
    (0x1f, "SSW", 0, "SetSingleWidth"),
    (0x1e, "SSWCI", 0, "SetSingleWidthCutIn"),
    (0x61, "SUB", 0, "Subtract"),
    (0x00, "SVTCA", 1, "SetFPVectorToAxis"),
    (0x23, "SWAP", 0, "SwapTopStack"),
    (0x13, "SZP0", 0, "SetZonePointer0"),
    (0x14, "SZP1", 0, "SetZonePointer1"),
    (0x15, "SZP2", 0, "SetZonePointer2"),
    (0x16, "SZPS", 0, "SetZonePointerS"),
    (0x29, "UTP", 0, "UnTouchPt"),
    (0x70, "WCVTF", 0, "WriteCVTInFUnits"),
    (0x44, "WCVTP", 0, "WriteCVTInPixels"),
    (0x42, "WS", 0, "WriteStore"),
];

/// One opcode's instruction: what fontTools' `opcodeDict` maps it to.
#[derive(Clone, Copy)]
struct Op {
    mnemonic: &'static str,
    arg_bits: u8,
    base: u8,
    name: &'static str,
}

/// Every opcode's instruction, built at compile time from the tables above.
/// fontTools checks the stream (push) instructions first, so they win.
const OPCODES: [Option<Op>; 256] = {
    let mut ops: [Option<Op>; 256] = [None; 256];
    let tables = [STREAM_INSTRUCTIONS, INSTRUCTIONS];
    let mut t = 0;
    while t < tables.len() {
        let table = tables[t];
        let mut i = 0;
        while i < table.len() {
            let (base, mnemonic, arg_bits, name) = table[i];
            let mut k = 0usize;
            while k < 1 << arg_bits {
                let opcode = base as usize + k;
                if opcode < 256 && ops[opcode].is_none() {
                    ops[opcode] = Some(Op {
                        mnemonic,
                        arg_bits,
                        base,
                        name,
                    });
                }
                k += 1;
            }
            i += 1;
        }
        t += 1;
    }
    ops
};

/// fontTools.misc.textTools.num2binary for small bit counts.
fn num2binary(value: u8, bits: u8) -> String {
    (0..bits)
        .rev()
        .map(|i| if value >> i & 1 == 1 { '1' } else { '0' })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Dialect {
    Ttx,
    Vtt,
}

/// Disassemble bytecode into fontTools ("ttx") assembly, as
/// `str(InstructionStream(program_bytes=...))` does.
pub fn ttx_assembly(bytecode: &[u8]) -> Result<String, Error> {
    assembly(bytecode, Dialect::Ttx)
}

/// Disassemble bytecode into VTT assembly, as
/// `InstructionStream(program_bytes=...).vtt_assembly` does.
pub fn vtt_assembly(bytecode: &[u8]) -> Result<String, Error> {
    assembly(bytecode, Dialect::Vtt)
}

/// The font-wide `public.truetype.instructions` lib entry: the `cvt `,
/// `fpgm` and `prep` tables and the `maxp` limits.
pub fn font_lib(font: &FontRef) -> Result<Dict, Error> {
    let mut tt = Dict::new();
    tt.insert("formatVersion".into(), "1".into());
    if let Some(cvt) = font.table_data(Tag::new(b"cvt ")) {
        let values: Dict = cvt
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .map(|(i, c)| (i.to_string(), i16::from_be_bytes([c[0], c[1]]).into()))
            .collect();
        tt.insert("controlValue".into(), Value::Dict(values));
    }
    if let Some(fpgm) = font.table_data(Tag::new(b"fpgm")) {
        tt.insert("fontProgram".into(), lib_assembly(fpgm.as_bytes())?.into());
    }
    let maxp = font.maxp()?;
    for (key, value) in [
        ("maxFunctionDefs", maxp.max_function_defs()),
        ("maxInstructionDefs", maxp.max_instruction_defs()),
        // in the UFO 3 spec, but not extracted by extractor
        ("maxSizeOfInstructions", maxp.max_size_of_instructions()),
        ("maxStackElements", maxp.max_stack_elements()),
        ("maxStorage", maxp.max_storage()),
        ("maxTwilightPoints", maxp.max_twilight_points()),
        ("maxZones", maxp.max_zones()),
    ] {
        let value = value.ok_or("'maxp' version 0.5 is not supported")?;
        tt.insert(key.into(), value.into());
    }
    if let Some(prep) = font.table_data(Tag::new(b"prep")) {
        tt.insert(
            "controlValueProgram".into(),
            lib_assembly(prep.as_bytes())?.into(),
        );
    }
    Ok(tt)
}

/// What ufo-extractor stores in `public.truetype.instructions` for a program:
/// the TTX assembly between newlines.
pub fn lib_assembly(bytecode: &[u8]) -> Result<String, Error> {
    lib_assembly_with(bytecode, &mut Vec::new())
}

/// [`lib_assembly`], with a buffer to disassemble into. A font has a
/// program per glyph: reusing the buffer saves growing a string for each.
pub(crate) fn lib_assembly_with(bytecode: &[u8], scratch: &mut Vec<u8>) -> Result<String, Error> {
    let trimmed = ttx_assembly_into(bytecode, scratch)?.trim();
    let mut asm = String::with_capacity(trimmed.len() + 2);
    asm.push('\n');
    asm.push_str(trimmed);
    asm.push('\n');
    Ok(asm)
}

/// The longest text of an instruction: [`TtxOp::text`] has this size.
const TTX_TEXT: usize = 64;

/// How an instruction takes part in TTX assembly.
struct TtxOp {
    /// `{mnemonic}[{bits}]\t/* {name} */`, or for a push instruction what
    /// comes before the number of values: `{mnemonic}[ ]\t/* `. The text
    /// is `len` bytes long; copying all of a fixed size is much faster than
    /// copying a length that is only known at run time.
    text: [u8; TTX_TEXT],
    len: usize,
    /// EIF, ELSE and ENDF are indented one level less than what they end.
    dedent: bool,
    /// What follows ELSE, FDEF and IF is indented one level more.
    indent: bool,
    push: Option<Push>,
}

/// A push instruction's values.
struct Push {
    /// How many, when the opcode tells (PUSHB, PUSHW); NPUSHB and NPUSHW
    /// have the number in the next byte.
    count: Option<usize>,
    /// Whether they are words (two bytes, signed) or bytes.
    words: bool,
}

/// Every opcode's [`TtxOp`].
static TTX_OPS: LazyLock<Vec<Option<TtxOp>>> = LazyLock::new(|| {
    (0..=255u8)
        .map(|opcode| {
            let op = OPCODES[opcode as usize]?;
            let name = op.mnemonic;
            let push = matches!(name, "NPUSHB" | "NPUSHW" | "PUSHB" | "PUSHW").then(|| Push {
                count: name
                    .starts_with("PUSH")
                    .then(|| (opcode - op.base) as usize + 1),
                words: !name.ends_with('B'),
            });
            let line = if push.is_some() {
                // no bits for push instructions
                format!("{name}[ ]\t/* ")
            } else if op.arg_bits == 0 {
                format!("{name}[ ]\t/* {} */", op.name)
            } else {
                let bits = num2binary(opcode - op.base, op.arg_bits);
                format!("{name}[{bits}]\t/* {} */", op.name)
            };
            let mut text = [0; TTX_TEXT];
            text[..line.len()].copy_from_slice(line.as_bytes());
            Some(TtxOp {
                text,
                len: line.len(),
                dedent: matches!(name, "EIF" | "ELSE" | "ENDF"),
                indent: matches!(name, "ELSE" | "FDEF" | "IF"),
                push,
            })
        })
        .collect()
});

/// [`raw_assembly`] in the TTX dialect, written to `out`, which it returns
/// as text.
///
/// A font can have megabytes of glyph programs, so this goes by a table
/// made ahead (the text of an instruction depends on its opcode alone, but
/// for the values pushed), and it writes into room made ahead rather than
/// appending piece by piece.
fn ttx_assembly_into<'a>(bytecode: &[u8], out: &'a mut Vec<u8>) -> Result<&'a str, Error> {
    const PUSHED: &[u8; 17] = b" values pushed */";
    /// Two spaces per level of indentation.
    fn pad(out: &mut [u8], at: usize, indent: usize) -> usize {
        let end = at + 2 * indent;
        out[at..end].fill(b' ');
        end
    }
    let ops = &*TTX_OPS;
    let mut indent: usize = 0;
    // extractor's indentation can go below zero, which indents like zero
    let mut below: usize = 0;
    let mut bytes = bytecode.iter();
    let mut at = 0;
    while let Some(&opcode) = bytes.next() {
        let op = ops[opcode as usize].as_ref().ok_or_else(|| {
            let pos = bytecode.len() - bytes.len();
            format!("Illegal opcode 0x{opcode:02x} at offset 0x{pos:04x}.")
        })?;
        if op.dedent {
            if indent > 0 {
                indent -= 1;
            } else {
                below += 1;
            }
        }
        // "\n{pad}{cmd}[{bits}]\t/* {name} */"
        let room = 1 + 2 * indent + TTX_TEXT;
        if out.len() < at + room {
            out.resize((at + room) * 2, 0);
        }
        out[at] = b'\n';
        at = pad(out, at + 1, indent);
        out[at..at + TTX_TEXT].copy_from_slice(&op.text);
        at += op.len;
        if let Some(push) = &op.push {
            let mut byte = || bytes.next().copied().ok_or("truncated instruction stream");
            let count = match push.count {
                Some(count) => count,
                None => byte()? as usize,
            };
            // "{count} value(s) pushed */", then "\n{pad}{values}"
            let room = LONGEST_INT + PUSHED.len() + 1 + 2 * indent + count * (LONGEST_INT + 1);
            if out.len() < at + room {
                out.resize((at + room) * 2, 0);
            }
            at = write_int(out, at, count as i32);
            out[at..at + PUSHED.len()].copy_from_slice(PUSHED);
            if count == 1 {
                // " value pushed */"
                out[at + 6..at + 16].copy_from_slice(&PUSHED[7..]);
                at += 16;
            } else {
                at += 17;
            }
            for i in 0..count {
                let value = if push.words {
                    i16::from_be_bytes([byte()?, byte()?]) as i32
                } else {
                    byte()? as i32
                };
                if i == 0 {
                    out[at] = b'\n';
                    at = pad(out, at + 1, indent);
                } else {
                    out[at] = b' ';
                    at += 1;
                }
                at = write_int(out, at, value);
            }
        }
        if op.indent {
            if below > 0 {
                below -= 1;
            } else {
                indent += 1;
            }
        }
    }
    Ok(std::str::from_utf8(&out[..at]).expect("the assembly is ASCII"))
}

fn assembly(bytecode: &[u8], dialect: Dialect) -> Result<String, Error> {
    let asm = raw_assembly(bytecode, dialect)?;
    let asm = asm.trim();
    Ok(match dialect {
        Dialect::Ttx => asm.to_string(),
        Dialect::Vtt if asm.is_empty() => String::new(),
        Dialect::Vtt => format!("#PUSHOFF\n{asm}\n#PUSHON"),
    })
}

/// The assembly before extractor's `strip()`: each instruction starts with
/// a newline.
fn raw_assembly(bytecode: &[u8], dialect: Dialect) -> Result<String, Error> {
    let mut asm = String::new();
    match dialect {
        Dialect::Ttx => asm.push_str(ttx_assembly_into(bytecode, &mut Vec::new())?),
        Dialect::Vtt => vtt_assembly_into(bytecode, &mut asm)?,
    }
    Ok(asm)
}

/// [`raw_assembly`] in the VTT dialect, appended to `asm`.
fn vtt_assembly_into(bytecode: &[u8], asm: &mut String) -> Result<(), Error> {
    let mut indent: i32 = 0;
    let mut pos = 0usize;
    let mut args: Vec<i32> = Vec::new();
    let read_byte = |pos: &mut usize| -> Result<u8, Error> {
        let b = *bytecode.get(*pos).ok_or("truncated instruction stream")?;
        *pos += 1;
        Ok(b)
    };

    while pos < bytecode.len() {
        let opcode = read_byte(&mut pos)?;
        let op = OPCODES[opcode as usize]
            .ok_or_else(|| format!("Illegal opcode 0x{opcode:02x} at offset 0x{pos:04x}."))?;
        let cmd_name = op.mnemonic;
        let mut arg_bits = op.arg_bits;
        if matches!(cmd_name, "EIF" | "ELSE" | "ENDF") {
            indent -= 1;
        }

        let is_push = matches!(cmd_name, "NPUSHB" | "NPUSHW" | "PUSHB" | "PUSHW");
        args.clear();
        if is_push {
            let num_args = if cmd_name.starts_with("PUSH") {
                (opcode - op.base) as usize + 1
            } else {
                read_byte(&mut pos)? as usize
            };
            for _ in 0..num_args {
                if cmd_name.ends_with('B') {
                    args.push(read_byte(&mut pos)? as i32);
                } else {
                    let hi = read_byte(&mut pos)?;
                    let lo = read_byte(&mut pos)?;
                    args.push(i16::from_be_bytes([hi, lo]) as i32);
                }
            }
            arg_bits = 0; // no bits for push instructions
        }

        let pad = "  ".repeat(indent.max(0) as usize);
        let join = |args: &[i32]| -> String {
            args.iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        if is_push {
            asm.push_str(&format!("\n{pad}#PUSH, {}", join(&args)));
        } else if matches!(cmd_name, "JMPR" | "JROF") {
            // extractor checks for a misspelled "JPMR", so JMPR keeps no
            // args; JROF gets two placeholders
            let args = if cmd_name == "JROF" { "*, *" } else { "" };
            asm.push_str("\n#PUSHON");
            asm.push_str(&format!("\n{pad}{cmd_name}, {args}"));
            asm.push_str("\n#PUSHOFF");
        } else {
            let bits = if arg_bits == 0 {
                String::new()
            } else {
                bitstring_to_mnemonic(cmd_name, &num2binary(opcode - op.base, arg_bits))?
            };
            asm.push_str(&format!("\n{pad}{cmd_name}[{bits}]\t/* {} */", op.name));
        }

        if matches!(cmd_name, "ELSE" | "FDEF" | "IF") {
            indent += 1;
        }
    }
    Ok(())
}

fn bitstring_to_mnemonic(cmd_name: &str, bits: &str) -> Result<String, Error> {
    let pick = |zero: &str, one: &str| if bits == "0" { zero } else { one }.to_string();
    Ok(match cmd_name {
        "SVTCA" | "SPVTCA" | "SFVTCA" | "IUP" => pick("Y", "X"),
        "SPVTL" | "SFVTL" | "SDPVTL" => pick("r", "R"),
        "MDAP" | "MIAP" => pick("r", "R"),
        "SHP" | "SHC" | "SHZ" => pick("2", "1"),
        "MSIRP" => pick("m", "M"),
        "GC" | "MD" => pick("N", "O"),
        "ROUND" | "NROUND" => color_mnemonic(bits)?.to_string(),
        "MDRP" | "MIRP" => {
            let b = bits.as_bytes();
            let mut flags = String::new();
            flags.push(if b[0] == b'0' { 'm' } else { 'M' });
            flags.push(if b[1] == b'0' { '<' } else { '>' });
            flags.push(if b[2] == b'0' { 'r' } else { 'R' });
            flags + color_mnemonic(&bits[3..])?
        }
        _ => return Err(format!("no VTT mnemonic for {cmd_name}[{bits}]").into()),
    })
}

fn color_mnemonic(bits: &str) -> Result<&'static str, Error> {
    match bits {
        "00" => Ok("Gr"),
        "01" => Ok("Bl"),
        "10" => Ok("Wh"),
        _ => Err(format!("no VTT distance color for bits {bits}").into()),
    }
}
