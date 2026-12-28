//! The x86-64 kernel of the sequence stream. It writes the bits of the portable loop, with the same tables, and leaves
//! the same states. LLVM keeps many values of that loop on the stack and needs 131 instructions for a sequence. The
//! kernel needs 77.
//!
//! | Register | Value |
//! | --- | --- |
//! | `r8`, `r9`, `r15` | the word of the stream, its waiting bits, and the output |
//! | `r10`, `r11`, `r12` | the states of the literal length, the match length, and the offset |
//! | `r13`, `r14` | the tables, and the codes of the short lengths |
//! | `rsi` | the sequence. The stack holds the address of the first one |
//! | `rax`, `rcx`, `rdx`, `rdi` | scratch |

use core::{arch::asm, mem::offset_of};

use super::super::bits::Bits;
use super::super::fse::State;
use super::{LITERAL_BITS, LITERALS, LL_CODE, ML_CODE, Sequence, Sequences};

/// The codes of the literal lengths below 64, and of the match lengths below 128, less 3.
type Codes = ([u8; 64], [u8; 128]);
static CODES: Codes = (LL_CODE, ML_CODE);

/// Writes the sequences from the last one on while each has room for its longest form. Gives the ones that are left.
///
/// # Safety
///
/// The CPU must support BMI2 and LZCNT.
#[target_feature(enable = "bmi2,lzcnt")]
#[expect(
    unsafe_code,
    reason = "the kernel reads the sequences and the tables, and writes the output"
)]
pub(super) fn sequences<'s>(
    tables: &Sequences,
    mut rest: &'s [Sequence],
    bits: &mut Bits<'_>,
    [ll, ml, of]: [&mut State; 3],
) -> &'s [Sequence] {
    loop {
        // A sequence has at most two stores of 8 bytes, and each moves the output by at most 7.
        let room = bits.out.len().saturating_sub(bits.at + 8) / 14;
        let (left, now) = rest.split_at(rest.len().saturating_sub(room));
        let Some(last) = now.last() else {
            return rest;
        };
        let start = bits.out.as_mut_ptr();
        let mut end = start.wrapping_add(bits.at);
        // SAFETY: the kernel reads the sequences of `now`, and the output has room for each store. Each code is below 64,
        // and a table has as many cells. A cell and a state of the same table give one of its slots.
        unsafe {
            asm!(
                "push rdi",
                ".p2align 5",
                // The code of the offset, the low bits of its state, and its next state.
                "2: lzcnt eax, dword ptr [rsi]; xor eax, 31",
                "mov ecx, dword ptr [r13 + rax*8 + {OF}]; add ecx, r12d; shr ecx, 16",
                "bzhi edx, r12d, ecx; shlx rdx, rdx, r9; or r8, rdx; add r9d, ecx",
                "shrx r12d, r12d, ecx; movsx ecx, word ptr [r13 + rax*8 + {OF} + 4]; add ecx, r12d",
                "movzx r12d, word ptr [r13 + rcx*2 + {OF_STATES}]",
                // The same for the match length. Then `edi` has the count of its extra bits.
                "mov edi, dword ptr [rsi + 4]; shr edi, {LITERAL_BITS}; cmp edi, 128; jae 5f",
                "movzx edi, byte ptr [r14 + rdi + {ML_CODES}]",
                "3: mov ecx, dword ptr [r13 + rdi*8 + {ML}]; add ecx, r11d; shr ecx, 16",
                "bzhi edx, r11d, ecx; shlx rdx, rdx, r9; or r8, rdx; add r9d, ecx",
                "shrx r11d, r11d, ecx; movsx ecx, word ptr [r13 + rdi*8 + {ML} + 4]; add ecx, r11d",
                "movzx r11d, word ptr [r13 + rcx*2 + {ML_STATES}]",
                "movzx edi, byte ptr [r13 + rdi*8 + {ML} + 6]",
                // The same for the literal length, and its extra bits.
                "mov eax, dword ptr [rsi + 4]; and eax, {LITERALS}; cmp eax, 64; jae 6f",
                "movzx eax, byte ptr [r14 + rax + {LL_CODES}]",
                "4: mov ecx, dword ptr [r13 + rax*8 + {LL}]; add ecx, r10d; shr ecx, 16",
                "bzhi edx, r10d, ecx; shlx rdx, rdx, r9; or r8, rdx; add r9d, ecx",
                "shrx r10d, r10d, ecx; movsx ecx, word ptr [r13 + rax*8 + {LL} + 4]; add ecx, r10d",
                "movzx r10d, word ptr [r13 + rcx*2 + {LL_STATES}]",
                "movzx eax, byte ptr [r13 + rax*8 + {LL} + 6]",
                "bzhi edx, dword ptr [rsi + 4], eax; shlx rdx, rdx, r9; or r8, rdx; add r9d, eax",
                // The word has room for the other extra bits in most cases.
                "lzcnt eax, dword ptr [rsi]; xor eax, 31",
                "lea ecx, [r9 + rdi]; add ecx, eax; cmp ecx, 64; jae 7f",
                "8: mov ecx, dword ptr [rsi + 4]; shr ecx, {LITERAL_BITS}",
                "bzhi edx, ecx, edi; shlx rdx, rdx, r9; or r8, rdx; add r9d, edi",
                "bzhi edx, dword ptr [rsi], eax; shlx rdx, rdx, r9; or r8, rdx; add r9d, eax",
                "mov qword ptr [r15], r8; mov ecx, r9d; and ecx, 56; shrx r8, r8, rcx",
                "shr ecx, 3; add r15, rcx; and r9d, 7",
                "sub rsi, 8; cmp rsi, qword ptr [rsp]; jae 2b",
                "jmp 9f",
                // The codes of long lengths, as `match_code` and `literal_code` give them.
                "5: lzcnt edi, edi; neg edi; add edi, 67; jmp 3b",
                "6: lzcnt eax, eax; neg eax; add eax, 50; jmp 4b",
                "7: mov qword ptr [r15], r8; mov ecx, r9d; and ecx, 56; shrx r8, r8, rcx",
                "shr ecx, 3; add r15, rcx; and r9d, 7; jmp 8b",
                "9: pop rdi",
                inout("rdi") now.as_ptr() => _,
                inout("rsi") last => _,
                inout("r8") bits.acc,
                inout("r9d") bits.n,
                inout("r10d") ll.0,
                inout("r11d") ml.0,
                inout("r12d") of.0,
                in("r13") tables,
                in("r14") &raw const CODES,
                inout("r15") end,
                out("rax") _,
                out("rcx") _,
                out("rdx") _,
                LITERAL_BITS = const LITERAL_BITS,
                LITERALS = const LITERALS,
                LL_CODES = const offset_of!(Codes, 0),
                ML_CODES = const offset_of!(Codes, 1),
                LL = const offset_of!(Sequences, ll.table.cells),
                ML = const offset_of!(Sequences, ml.table.cells),
                OF = const offset_of!(Sequences, of.table.cells),
                LL_STATES = const offset_of!(Sequences, ll.table.states),
                ML_STATES = const offset_of!(Sequences, ml.table.states),
                OF_STATES = const offset_of!(Sequences, of.table.states),
            );
        }
        bits.at = end.addr() - start.addr();
        rest = left;
    }
}
