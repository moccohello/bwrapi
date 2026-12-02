//! Inline patches on the game's own code: each site jumps into a stub that calls this DLL around the site's copied
//! instructions — a pass on every step of the match loop, a paused or ended replay's included, and before the match cleanup's leave call, the repair and refund
//! counts, the frame time the trigger run takes, and the integrity state set behind every write of the count it is
//! checked against (`coexist`). A DLL that comes after the game remapped its image has no writable view of it and keeps
//! the page-fault path.

use std::ops::Range;

use crate::instruction::{
    argument_register, call_register, jump_bytes, relocatable_prefix, relocated_prefix, restore_state, save_state, trailing_call, JUMP_BYTES, LONGEST,
};

const MAX_PREFIX: usize = 2 * LONGEST;
const STUB_SLOT: usize = 0x100;

/// What a stub passes to its gates: a pass, or the first totals column a resource site adds to (0 repair, 2 refund).
const KIND_PASS: u32 = u32::MAX;
/// The site hands the trigger run its frame time in the accumulator, which the stub filters through a gate.
const KIND_TRIGGER_DELAY: u32 = u32::MAX - 1;
const KIND_REPAIR: u32 = 0;
const KIND_REFUND: u32 = 2;
/// A `call` the game makes to look one page of its code over: for the length of that call every jump the game's code
/// carries, a site's or a detour's entry, gives way to the game's own bytes, so the check finds what it expects.
const KIND_PAGE_CHECK: u32 = u32::MAX - 2;
/// An instruction that writes the count the integrity checkpoints derive their expected value from: the stub mends
/// the state right behind it.
const KIND_MEND: u32 = u32::MAX - 3;

/// mov ecx, eax
const ACCUMULATOR_ARGUMENT: [u8; 2] = [0x89, 0xc1];

struct Plan {
    address: usize,
    kind: u32,
    prefix: [u8; MAX_PREFIX],
    prefix_len: usize,
    /// The end of the copied instructions the gates surround: the `lead` ones and the site's own instruction after them.
    first: usize,
}

/// The patch of the site whose instruction stands `lead` bytes into `code`, the game's code at `address`: the run of whole
/// instructions from `address` through that one and on until the jump fits. `None` when `lead` is no instruction boundary,
/// or the run cannot move or reaches past a return or jump.
fn plan_at(address: usize, kind: u32, lead: usize, code: &[u8], wide: bool) -> Option<Plan> {
    if relocatable_prefix(code, wide, lead)? != lead {
        return None;
    }
    let first = relocatable_prefix(code, wide, lead + 1)?;
    let prefix_len = relocatable_prefix(code, wide, first.max(JUMP_BYTES))?;
    let mut plan = Plan { address, kind, prefix: [0; MAX_PREFIX], prefix_len, first };
    plan.prefix[..prefix_len].copy_from_slice(&code[..prefix_len]);
    Some(plan)
}

/// Assembles the stub of one site, placed at `stub`: full state save, `before(kind)`, restore, the copied instructions
/// through the site's own, state save, `after(kind)`, restore, the rest of the copied instructions, and the jump back to
/// `address + prefix_len`. A gate left out leaves out its save and restore too.
/// A return inside the rest ends the stub the way it ended the site; the jump back stays behind it, unreached. A call that
/// closes the copied instructions is entered as [`emit_filter`] enters its call, so the callee returns into the game.
fn emit_stub(stub: usize, plan: &Plan, before: Option<usize>, after: Option<usize>, wide: bool, out: &mut Vec<u8>) -> Option<()> {
    let surround = |out: &mut Vec<u8>, target: usize| {
        out.extend(save_state(wide));
        out.extend(argument_register(plan.kind));
        out.extend(call_register(target, wide));
        out.extend(restore_state(wide));
    };
    let first = plan.first;
    let call = trailing_call(&plan.prefix[..plan.prefix_len], wide);
    if let Some(before) = before {
        surround(out, before);
    }
    copy(stub, plan, 0..first, wide, out)?;
    if let Some(after) = after {
        surround(out, after);
    }
    match call {
        Some(call) => {
            copy(stub, plan, first..call, wide, out)?;
            enter_call(stub, plan, call, wide, out)
        }
        None => {
            copy(stub, plan, first..plan.prefix_len, wide, out)?;
            jump_back(stub, plan, out)
        }
    }
}

/// Assembles the stub of a site that sets up a `call` the game makes and leaves the called run's frame-time value in the
/// accumulator: the site's own setup runs (byte for byte, so a thread stopped between those instructions lands at the same
/// offset here), `gate(value)` replaces the value, and the stub tail-jumps into the call with the game's own return
/// address pushed. The called run returns into the game past the call, never into the stub, so no return address of the
/// game's points inside the unwind-less stub region.
fn emit_filter(stub: usize, plan: &Plan, gate: usize, wide: bool, out: &mut Vec<u8>) -> Option<()> {
    let call = plan.prefix_len.checked_sub(JUMP_BYTES)?;
    if plan.prefix.get(call) != Some(&0xe8) {
        return None;
    }
    copy(stub, plan, 0..call, wide, out)?;
    if wide {
        // The setup left the value in ecx; gate(ecx) answers in eax, which becomes the call's ecx again.
        out.extend(call_register(gate, true));
        out.extend_from_slice(&ACCUMULATOR_ARGUMENT);
    } else {
        // The setup pushed the value and left it in eax; gate(eax) answers in eax, which overwrites the pushed value.
        out.extend_from_slice(&ACCUMULATOR_ARGUMENT);
        out.extend(call_register(gate, false));
        out.extend_from_slice(&[0x89, 0x04, 0x24]); // mov [esp], eax
    }
    enter_call(stub, plan, call, wide, out)
}

/// Enters the site's closing `call` at `call` the way the site does, its return address pushed and a jump into the
/// callee: on x64 the callee's frame then unwinds into the game function, not into the stub region's leaf entry.
fn enter_call(stub: usize, plan: &Plan, call: usize, wide: bool, out: &mut Vec<u8>) -> Option<()> {
    let end = plan.address + plan.prefix_len;
    push_address(end, wide, out);
    let relative = i32::from_le_bytes(plan.prefix[call + 1..call + JUMP_BYTES].try_into().ok()?);
    let target = end.wrapping_add(relative as usize);
    let jump_at = stub + out.len();
    out.extend_from_slice(&jump_bytes(jump_at, target)?);
    Some(())
}

/// Pushes the absolute address without touching a register: `push imm32`, and on x64 the high half written over the sign extension.
fn push_address(address: usize, wide: bool, out: &mut Vec<u8>) {
    out.push(0x68); // push imm32
    out.extend_from_slice(&(address as u32).to_le_bytes());
    if wide {
        out.extend_from_slice(&[0xc7, 0x44, 0x24, 0x04]); // mov dword [rsp+4], imm32
        out.extend_from_slice(&((address as u64 >> 32) as u32).to_le_bytes());
    }
}

fn copy(stub: usize, plan: &Plan, range: Range<usize>, wide: bool, out: &mut Vec<u8>) -> Option<()> {
    let placement = stub + out.len();
    let start = out.len();
    out.resize(start + range.len(), 0);
    relocated_prefix(&plan.prefix[range.clone()], wide, range.len(), plan.address + range.start, placement, &mut out[start..])?;
    Some(())
}

fn jump_back(stub: usize, plan: &Plan, out: &mut Vec<u8>) -> Option<()> {
    let jump_at = stub + out.len();
    out.extend_from_slice(&jump_bytes(jump_at, plan.address + plan.prefix_len)?);
    Some(())
}

/// Assembles the stub of a site whose `call` closes the copied instructions and that the stub makes itself: the gates
/// take the sites' jumps out before the call and put them back once the callee has returned into the stub. The call goes
/// out as it is, through no saved register, so its answer in the accumulator stays the callee's.
fn emit_page_check(stub: usize, plan: &Plan, take_out: usize, put_back: usize, wide: bool, out: &mut Vec<u8>) -> Option<()> {
    let call = plan.prefix_len.checked_sub(JUMP_BYTES)?;
    if plan.prefix.get(call) != Some(&0xe8) || call == 0 {
        return None;
    }
    let end = plan.address + plan.prefix_len;
    let relative = i32::from_le_bytes(plan.prefix[call + 1..call + JUMP_BYTES].try_into().ok()?);
    let target = end.wrapping_add(relative as usize);
    let gate = |out: &mut Vec<u8>, target: usize| {
        out.extend(save_state(wide));
        out.extend(argument_register(0));
        out.extend(call_register(target, wide));
        out.extend(restore_state(wide));
    };
    gate(out, take_out);
    copy(stub, plan, 0..call, wide, out)?;
    let at = stub + out.len();
    let relative = i32::from_le_bytes(jump_bytes(at, target)?[1..].try_into().ok()?);
    out.push(0xe8);
    out.extend_from_slice(&relative.to_le_bytes());
    gate(out, put_back);
    jump_back(stub, plan, out)
}

mod imp {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::sync::{Mutex, OnceLock};

    use bwrapi_layout::{IntegrityLayout, Layout, ResourceWrite};
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{VirtualFree, VirtualProtect, MEM_RELEASE, PAGE_EXECUTE_READ};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    use windows_sys::Win32::System::SystemInformation::GetTickCount64;

    use super::{
        emit_filter, emit_page_check, emit_stub, plan_at, Plan, KIND_MEND, KIND_PAGE_CHECK, KIND_PASS, KIND_REFUND, KIND_REPAIR, KIND_TRIGGER_DELAY,
        STUB_SLOT,
    };
    use crate::detour::{alloc_region, code_at, Refusal};
    use crate::instruction::{jump_bytes, JUMP_BYTES, WIDE};
    use crate::{boot, resources};

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    /// The module and the integrity cells the mend stubs set the state from.
    static MENDED: OnceLock<(usize, IntegrityLayout)> = OnceLock::new();
    /// A jump that stands in the game's code, a patch site's or a detour's entry: where it is written, the bytes it
    /// covers, and where a thread stopped inside those bytes resumes.
    #[derive(Clone, Copy)]
    struct Standing {
        address: usize,
        write: usize,
        original: [u8; JUMP_BYTES],
        jump: [u8; JUMP_BYTES],
        covered: usize,
        resume: usize,
        keeps_offset: bool,
    }

    impl Standing {
        fn land(&self, at: usize) -> Option<usize> {
            let inside = at > self.address && at < self.address + self.covered;
            inside.then(|| self.resume + if self.keeps_offset { at - self.address } else { 0 })
        }
    }

    /// Every jump the game's code carries: the page checks take all of them out and put them back.
    static STANDING: Mutex<Vec<Standing>> = Mutex::new(Vec::new());
    /// The tick, in milliseconds, at which the jumps last came out; 0 while they stand.
    static OUT_SINCE: AtomicU64 = AtomicU64::new(0);
    /// How long the jumps may stay out before the watcher thread puts them back itself: one call the stub makes.
    pub(crate) const OUT_LIMIT_MS: u64 = 2_000;

    /// Whether the game's code carries the hooks: `resources` then leaves its pages writable.
    pub(crate) fn active() -> bool {
        ACTIVE.load(Acquire)
    }

    /// Patches every site the layout names, or none of them. Whatever came of it, the section watch has served its purpose.
    pub(crate) fn install(module: usize, layout: &Layout) {
        // A build whose checks the layout does not meet keeps the page-fault path: they would end the game once the code
        // carries patches.
        let traced = crate::coexist::traced(&layout.integrity);
        let early = boot::EARLY_BOOT.load(Acquire);
        let remapped = crate::sections::saw_sections();
        if traced || !layout.code_sites.page_checks.is_empty() && !active() && (early || remapped) {
            if let Err(reason) = unsafe { patch_all(module, layout) } {
                crate::bwapi::log(&format!("code patches: not installed, {reason}"));
            }
        } else {
            crate::bwapi::log(&format!(
                "code patches: not installed, the DLL was loaded after the game's own code ran (it loaded early: {early}; the game's remapped image was seen: {remapped}; {})",
                crate::sections::describe()
            ));
        }
        crate::sections::stop();
    }

    unsafe fn patch_all(module: usize, layout: &Layout) -> Result<(), String> {
        let mut no_alias = None;
        if boot::ALIAS_BASE.load(Acquire) == 0 {
            match crate::sections::map_alias(module, layout) {
                Ok(alias) => boot::ALIAS_BASE.store(alias, Release),
                Err(reason) => no_alias = Some(reason),
            }
        }
        let (sites, writes) = (layout.code_sites, layout.resource_writes);
        // The count's writes come first: from the first jump on, the state must stand at what the checkpoints expect.
        let wanted = layout
            .integrity
            .expected_writes
            .iter()
            .map(|&write| (write, KIND_MEND))
            .chain(
                [(sites.step, KIND_PASS), (sites.leave, KIND_PASS), (sites.trigger_delay, KIND_TRIGGER_DELAY)]
                    .into_iter()
                    .map(|(rva, kind)| (ResourceWrite { at: rva, lead: 0 }, kind)),
            )
            .chain(writes.repairs.iter().map(|&write| (write, KIND_REPAIR)))
            .chain(writes.refunds.iter().map(|&write| (write, KIND_REFUND)))
            .chain(sites.page_checks.iter().map(|&call| (call, KIND_PAGE_CHECK)))
            .collect::<Vec<(ResourceWrite, u32)>>();
        let plans = wanted
            .iter()
            .map(|&(write, kind)| {
                let address = module + write.at - write.lead;
                plan(address, write.lead, kind).ok_or_else(|| match unsafe { code_at(address) } {
                    Some(code) => format!(
                        "the site at module+{:#x} (kind {kind:#x}) cannot be patched: its bytes are {:02x?}",
                        write.at - write.lead,
                        &code[..code.len().min(16)]
                    ),
                    None => format!("the site at module+{:#x} (kind {kind:#x}) is not readable", write.at - write.lead),
                })
            })
            .collect::<Result<Vec<Plan>, String>>()?;
        let reach: Vec<(usize, usize)> = plans.iter().map(|plan| (plan.address, plan.address + plan.prefix_len)).collect();
        let region = alloc_region(module, plans.len() * STUB_SLOT + table_bytes(plans.len()), &reach);
        if region == 0 {
            return Err(format!("no memory for the stubs within reach of the {} sites", plans.len()));
        }
        if !place_stubs(region, &plans) {
            release_region(region);
            return Err("the stubs could not be placed".to_owned());
        }
        // This runs on the game thread, the one that raises the count, so the state stays right until the stubs take over.
        let _ = MENDED.set((module, layout.integrity));
        crate::coexist::mend(module, &layout.integrity);
        let standing = |index: usize, plan: &Plan| {
            let stub = region + index * STUB_SLOT;
            Some(Standing {
                address: plan.address,
                write: boot::writable(plan.address, module),
                original: plan.prefix[..JUMP_BYTES].try_into().ok()?,
                jump: jump_bytes(plan.address, stub)?,
                covered: plan.prefix_len,
                resume: stub,
                keeps_offset: plan.kind == KIND_TRIGGER_DELAY,
            })
        };
        let mut sites = Vec::with_capacity(plans.len());
        let mut refusal = None;
        let failed = plans.iter().enumerate().position(|(index, plan)| match standing(index, plan).map(|site| (patch_site(&site), site)) {
            Some((Ok(()), site)) => {
                sites.push(site);
                false
            }
            Some((Err(refused), _)) => {
                refusal = Some(refused);
                true
            }
            None => true,
        });
        let Some(failed) = failed else {
            crate::lock(&STANDING).extend_from_slice(&sites);
            ACTIVE.store(true, Release);
            return Ok(());
        };
        // The page checks are patched last, so restoring in order and stopping at the first site that keeps its jump
        // leaves every page check of a game that still carries jumps in place to take them out.
        let restored = plans[..failed].iter().position(|plan| restore_site(module, plan).is_err()).unwrap_or(failed);
        if restored == failed {
            unname_the_region(region, plans.len());
            release_region(region);
        } else {
            // A site that kept its jump still runs its stub: the code carries hooks, so the stubs do the counting and
            // the integrity mending runs, and the page-fault path stays off, which would count those writes again.
            crate::lock(&STANDING).extend_from_slice(&sites[restored..]);
            ACTIVE.store(true, Release);
        }
        Err(format!(
            "site {failed} of {} could not be written ({}); {restored} of the sites already written were put back; writable view of the image: {}; {}",
            plans.len(),
            refusal.map_or_else(|| "its jump cannot reach the stub".to_owned(), |refusal| refusal.to_string()),
            no_alias.as_deref().unwrap_or("kept"),
            crate::sections::describe(),
        ))
    }

    fn plan(address: usize, lead: usize, kind: u32) -> Option<Plan> {
        plan_at(address, kind, lead, unsafe { code_at(address) }?, WIDE)
    }

    /// Writes the stubs and, on x64, the function table of the region, turns it executable and, last, names it: a
    /// failure leaves nothing named.
    unsafe fn place_stubs(region: usize, plans: &[Plan]) -> bool {
        let (before, after) = (before as *const () as usize, after as *const () as usize);
        for (index, plan) in plans.iter().enumerate() {
            let stub = region + index * STUB_SLOT;
            let mut code = Vec::with_capacity(STUB_SLOT);
            let emitted = match plan.kind {
                KIND_TRIGGER_DELAY => emit_filter(stub, plan, trigger_delay as *const () as usize, WIDE, &mut code),
                KIND_PASS => emit_stub(stub, plan, Some(before), None, WIDE, &mut code),
                KIND_MEND => emit_stub(stub, plan, None, Some(mend as *const () as usize), WIDE, &mut code),
                KIND_PAGE_CHECK => emit_page_check(stub, plan, take_out as *const () as usize, put_back as *const () as usize, WIDE, &mut code),
                _ => emit_stub(stub, plan, Some(before), Some(after), WIDE, &mut code),
            };
            if emitted.is_none() {
                return false;
            }
            std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        }
        if WIDE {
            write_table(region, plans.len());
        }
        let mut previous = 0;
        let span = plans.len() * STUB_SLOT + table_bytes(plans.len());
        if VirtualProtect(region as _, span, PAGE_EXECUTE_READ, &mut previous) == 0 {
            return false;
        }
        FlushInstructionCache(GetCurrentProcess(), region as _, span);
        !WIDE || unsafe { name_the_region(region, plans.len()) }
    }

    fn release_region(region: usize) {
        unsafe { VirtualFree(region as _, 0, MEM_RELEASE) };
    }

    #[repr(C)]
    struct RuntimeFunction {
        begin: u32,
        end: u32,
        unwind: u32,
    }

    /// UNWIND_INFO: version 1 in the low three bits and no flags, no prologue, no unwind codes.
    const LEAF_UNWIND_INFO: [u8; 4] = [1, 0, 0, 0];

    /// x86 code unwinds by its frames: only x64 names the region.
    fn table_bytes(stubs: usize) -> usize {
        if WIDE {
            stubs * std::mem::size_of::<RuntimeFunction>() + LEAF_UNWIND_INFO.len()
        } else {
            0
        }
    }

    /// The stub region joins the runtime's function lookup under `RtlAddFunctionTable`, so nothing that walks the stack
    /// of a hooked call sees unnamed memory: one entry per stub slot, each naming the same unwind info. It carries no
    /// unwind codes, for the stubs join their sites with jumps and an exception inside one cannot unwind through it either way.
    unsafe fn name_the_region(region: usize, stubs: usize) -> bool {
        let Some(add) = bwrapi_client::system::procedure("ntdll.dll", b"RtlAddFunctionTable\0") else {
            return false;
        };
        type AddFunctionTable = unsafe extern "system" fn(*const RuntimeFunction, u32, u64) -> u8;
        let add: AddFunctionTable = unsafe { std::mem::transmute(add) };
        unsafe { add((region + stubs * STUB_SLOT) as *const RuntimeFunction, stubs as u32, region as u64) != 0 }
    }

    /// Takes the region out of the function lookup before it is freed; x86 never named it and has no such call.
    fn unname_the_region(region: usize, stubs: usize) {
        let Some(delete) = bwrapi_client::system::procedure("ntdll.dll", b"RtlDeleteFunctionTable\0") else {
            return;
        };
        type DeleteFunctionTable = unsafe extern "system" fn(*const RuntimeFunction) -> u8;
        let delete: DeleteFunctionTable = unsafe { std::mem::transmute(delete) };
        unsafe { delete((region + stubs * STUB_SLOT) as *const RuntimeFunction) };
    }

    unsafe fn write_table(region: usize, stubs: usize) {
        let at = region + stubs * STUB_SLOT;
        let info = stubs * std::mem::size_of::<RuntimeFunction>();
        for index in 0..stubs {
            let entry = at + index * std::mem::size_of::<RuntimeFunction>();
            unsafe {
                std::ptr::write(
                    entry as *mut RuntimeFunction,
                    RuntimeFunction {
                        begin: (index * STUB_SLOT) as u32,
                        end: ((index + 1) * STUB_SLOT) as u32,
                        unwind: (stubs * STUB_SLOT + info) as u32,
                    },
                );
            }
        }
        unsafe { std::ptr::copy_nonoverlapping(LEAF_UNWIND_INFO.as_ptr(), (at + info) as *mut u8, LEAF_UNWIND_INFO.len()) };
    }

    /// Writes the jump over the site's first bytes with every other thread stopped: one standing inside the covered
    /// instructions resumes in the stub. A filter stub mirrors the site's setup bytes at its own entry, so such a
    /// thread resumes at the matching offset and repeats none of them. The before-gate stubs instead restart their
    /// covered instructions from the top; a thread can only be stopped inside one of those sites if another thread is
    /// part way through it, and they are instructions of the game's match loop and cleanup, which the one thread this
    /// patch runs on also runs — so no other thread is ever inside them. Each mend site is one instruction long enough
    /// for the jump, which no thread can stand inside. The write goes through the writable copy when
    /// there is one, through a protection window when there is none.
    unsafe fn patch_site(site: &Standing) -> Result<(), Refusal> {
        write_standing(site, &site.jump)
    }

    /// Writes `bytes` over a standing jump's place with every other thread stopped, one inside the covered bytes moved
    /// to where the jump resumes it.
    unsafe fn write_standing(site: &Standing, bytes: &[u8; JUMP_BYTES]) -> Result<(), Refusal> {
        let landed =
            crate::detour::while_others_stopped(|context| site.land(crate::detour::instruction(context)), || show(site.address, site.write, bytes));
        if landed.is_ok() {
            FlushInstructionCache(GetCurrentProcess(), site.address as _, JUMP_BYTES);
        }
        landed
    }

    /// Writes a detour's entry jump at `address`, through `write`, and keeps it with the patch sites' jumps, so a page
    /// check reads the entry's own bytes too. A thread stopped inside the covered bytes resumes at the same offset in
    /// `trampoline`, which runs them. Refused when the other threads could not be stopped for the write.
    pub(crate) unsafe fn stand(address: usize, write: usize, jump: [u8; JUMP_BYTES], trampoline: usize, covered: usize) -> Result<(), Refusal> {
        let site = Standing {
            address,
            write,
            original: std::ptr::read_volatile(address as *const [u8; JUMP_BYTES]),
            jump,
            covered,
            resume: trampoline,
            keeps_offset: true,
        };
        let mut standing = crate::lock(&STANDING);
        let landed = write_standing(&site, &jump);
        if landed.is_ok() {
            standing.push(site);
        }
        landed
    }

    /// Puts the own bytes back at `address`, where [`stand`] wrote a jump; false when the other threads could not be
    /// stopped for it, and the jump stands on.
    pub(crate) unsafe fn withdraw(address: usize) -> bool {
        let mut standing = crate::lock(&STANDING);
        let Some(index) = standing.iter().position(|site| site.address == address) else {
            return false;
        };
        let site = standing[index];
        let landed = write_standing(&site, &site.original).is_ok();
        if landed {
            standing.remove(index);
        }
        landed
    }

    /// Puts the site's first bytes back with every other thread stopped: one standing inside them
    /// resumes at the site, whose instructions are whole again by then.
    unsafe fn restore_site(module: usize, plan: &Plan) -> Result<(), Refusal> {
        let original: &[u8] = &plan.prefix[..JUMP_BYTES];
        let site = plan.address;
        let landed = crate::detour::while_others_stopped(
            |context| {
                let at = crate::detour::instruction(context);
                (at > site && at < site + plan.prefix_len).then_some(site)
            },
            || write_site(module, plan, original),
        );
        if landed.is_ok() {
            FlushInstructionCache(GetCurrentProcess(), plan.address as _, JUMP_BYTES);
        }
        landed
    }

    unsafe fn write_site(module: usize, plan: &Plan, bytes: &[u8]) -> bool {
        show(plan.address, boot::writable(plan.address, module), bytes)
    }

    /// Writes `bytes` over the site at `address`: straight through `write`, its writable copy, when there is one, else at
    /// `address` itself inside a protection window, for the game's code pages take no write.
    unsafe fn show(address: usize, write: usize, bytes: &[u8]) -> bool {
        if write != address {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), write as *mut u8, bytes.len());
            return true;
        }
        crate::detour::with_writable(address, bytes.len(), |at| std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len())).is_some()
    }

    /// Writes `bytes` of every standing site; a site whose page took no write is counted and logged once.
    unsafe fn show_all(bytes: impl Fn(&Standing) -> &[u8]) {
        static REPORTED: AtomicBool = AtomicBool::new(false);
        let failed = crate::lock(&STANDING).iter().filter(|site| !unsafe { show(site.address, site.write, bytes(site)) }).count();
        if failed > 0 && !REPORTED.swap(true, Relaxed) {
            crate::bwapi::log(&format!("code patches: {failed} sites could not be written while a call ran through its stub"));
        }
    }

    unsafe extern "C" fn take_out() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            unsafe { show_all(|site| &site.original) };
            OUT_SINCE.store(ticks(), Relaxed);
        }));
    }

    unsafe extern "C" fn put_back() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            unsafe { show_all(|site| &site.jump) };
            OUT_SINCE.store(0, Relaxed);
        }));
    }

    fn ticks() -> u64 {
        unsafe { GetTickCount64() }
    }

    /// How long the jumps have been out; zero while they stand.
    pub(crate) fn out_for() -> u64 {
        let since = OUT_SINCE.load(Relaxed);
        if since == 0 {
            return 0;
        }
        ticks().saturating_sub(since)
    }

    /// Puts the jumps back from another thread, each with every other thread stopped as at the first writing: for a
    /// call that never returned into its stub, an exception having unwound past it. The pages are read first, for the
    /// call may have ended with a page still in a state of its own: a site that does not show its own bytes is left.
    pub(crate) fn put_back_from_watcher() {
        let standing = crate::lock(&STANDING);
        let mut put = 0;
        for site in standing.iter() {
            let shown = unsafe { std::ptr::read_volatile(site.write as *const [u8; JUMP_BYTES]) };
            if shown == site.jump {
                put += 1;
            } else if shown == site.original {
                put += usize::from(unsafe { write_standing(site, &site.jump) }.is_ok());
            }
        }
        OUT_SINCE.store(0, Relaxed);
        if put != standing.len() {
            crate::bwapi::log(&format!("code patches: {} of {} sites put back after a call that did not return", put, standing.len()));
        }
    }

    // A panic must not unwind into the game's frames: the gates stop it here.
    member_fn! {
        unsafe fn before(kind: u32) {
            let _ = catch_unwind(|| {
                if kind == KIND_PASS {
                    crate::hook::frame_step();
                } else {
                    resources::economy_before(kind as usize);
                }
            });
        }
    }

    member_fn! {
        unsafe fn after(kind: u32) {
            let _ = catch_unwind(|| resources::economy_after(kind as usize));
        }
    }

    member_fn! {
        unsafe fn mend(_kind: u32) {
            if let Some((module, integrity)) = MENDED.get() {
                let _ = catch_unwind(|| crate::coexist::mend(*module, integrity));
            }
        }
    }

    member_fn! {
        unsafe fn trigger_delay(ms: u32) -> u32 {
            catch_unwind(AssertUnwindSafe(|| {
                crate::hook::game_state().map_or(ms, |(memory, layout)| crate::commands::trigger_delay(memory, layout, ms))
            }))
            .unwrap_or(ms)
        }
    }
}

pub(crate) use imp::{active, install, out_for, put_back_from_watcher, stand, withdraw, OUT_LIMIT_MS};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instruction::{relocatable_length, JUMP_BYTES};

    fn plan(address: usize, kind: u32, prefix: &[u8]) -> Plan {
        let mut copy = [0; MAX_PREFIX];
        copy[..prefix.len()].copy_from_slice(prefix);
        let first = relocatable_length(prefix, true).unwrap();
        Plan { address, kind, prefix: copy, prefix_len: prefix.len(), first }
    }

    #[test]
    fn a_site_ending_its_function_is_planned_from_its_lead() {
        // sar eax, 2; add [rcx+0x30], eax; ret; and the next function, mov eax, 0x1234; ret.
        let code = [0xc1, 0xf8, 0x02, 0x01, 0x41, 0x30, 0xc3, 0xb8, 0x34, 0x12, 0x00, 0x00, 0xc3];
        for wide in [false, true] {
            assert!(plan_at(0x1003, 2, 0, &code[3..], wide).is_none());
            assert!(plan_at(0x1000, 2, 2, &code, wide).is_none());
            let site = plan_at(0x1000, 2, 3, &code, wide).unwrap();
            assert_eq!((site.first, site.prefix_len), (6, 6));
        }
        let site = plan_at(0x1000, KIND_PASS, 0, &[0x88, 0x44, 0x0a, 0x01, 0xe8, 0x2e, 0x29, 0xf3, 0xff], true).unwrap();
        assert_eq!((site.first, site.prefix_len), (4, 9));
    }

    fn surround(kind: u32, target: usize, wide: bool) -> Vec<u8> {
        let mut code = save_state(wide);
        code.extend(argument_register(kind));
        code.extend(call_register(target, wide));
        code.extend(restore_state(wide));
        code
    }

    #[test]
    fn stubs_fit_their_slots() {
        for wide in [false, true] {
            for prefix in [&[0xa4; MAX_PREFIX][..], &[0x89, 0x0a, 0x89, 0x0a, 0x89, 0x0a]] {
                let resource = plan(0x7ff6_1000, 2, prefix);
                let mut stub = Vec::new();
                emit_stub(0x7ff6_0000, &resource, Some(0x7ff0_0000), Some(0x7ff0_0100), wide, &mut stub).unwrap();
                assert!(stub.len() <= STUB_SLOT, "{:?}", (stub.len(), STUB_SLOT));
            }
        }
    }

    #[test]
    fn the_stub_copies_the_instructions_and_returns_past_them() {
        let prefix = &[0x89, 0x0a, 0x89, 0x0a, 0x89, 0x0a][..];
        let site = plan(0x7ff6_1000, 2, prefix);
        let stub_at = 0x7ff6_0000usize;
        let mut stub = Vec::new();
        emit_stub(stub_at, &site, Some(0x7ff0_0000), Some(0x7ff0_0100), true, &mut stub).unwrap();
        let end = stub.len();
        assert_eq!(stub[end - 5], 0xe9);
        let rel = i32::from_le_bytes(stub[end - 4..].try_into().unwrap());
        assert_eq!(stub_at as isize + end as isize + rel as isize, (site.address + site.prefix_len) as isize);
        let surround = surround(site.kind, 0, true).len();
        assert_eq!(&stub[surround..surround + 2], &[0x89, 0x0a]);
        assert_eq!(&stub[surround + 2 + surround..surround + 2 + surround + 4], &[0x89, 0x0a, 0x89, 0x0a]);
    }

    #[test]
    fn a_return_inside_the_rest_ends_the_stub_after_the_gates() {
        let prefix = &[0x01, 0x41, 0x30, 0xc3][..];
        let site = plan(0x7ff6_1000, 2, prefix);
        let mut stub = Vec::new();
        emit_stub(0x7ff6_0000, &site, Some(0x7ff0_0000), Some(0x7ff0_0100), false, &mut stub).unwrap();
        let surround = surround(site.kind, 0, false).len();
        assert_eq!(&stub[surround..surround + 3], &[0x01, 0x41, 0x30]);
        assert_eq!(stub[surround + 3 + surround], 0xc3);
        assert_eq!(stub.len(), surround + 3 + surround + 1 + JUMP_BYTES);
    }

    #[test]
    fn the_surrounds_call_the_gates_with_the_kind() {
        let site = plan(0x7ff6_1000, 2, &[0x89, 0x0a, 0x89, 0x0a, 0x89, 0x0a]);
        let (before, after) = (0x7ff0_0000usize, 0x7ff0_0100usize);
        let mut stub = Vec::new();
        emit_stub(0x7ff6_0000, &site, Some(before), Some(after), true, &mut stub).unwrap();
        let first = surround(site.kind, before, true);
        assert_eq!(&stub[..first.len()], &first[..]);
        let second = surround(site.kind, after, true);
        assert_eq!(&stub[first.len() + 2..first.len() + 2 + second.len()], &second[..]);
    }

    #[test]
    fn a_page_check_stub_takes_the_jumps_out_makes_the_call_and_puts_them_back() {
        // mov byte ptr [esi+0x4e], 2; call 0x2019 -- and push ebx; mov ecx, edi; call 0x2018.
        for (wide, prefix) in [false, true].into_iter().flat_map(|wide| {
            [&[0xc6, 0x46, 0x4e, 0x02, 0xe8, 0x10, 0, 0, 0][..], &[0x53, 0x8b, 0xcf, 0xe8, 0x10, 0, 0, 0]].map(|prefix| (wide, prefix))
        }) {
            let call = prefix.len() - JUMP_BYTES;
            assert_eq!(relocatable_prefix(prefix, wide, JUMP_BYTES), Some(prefix.len()));
            let site = plan(0x2000, KIND_PAGE_CHECK, prefix);
            let mut code = Vec::new();
            emit_page_check(0x1000, &site, 0x900, 0x950, wide, &mut code).unwrap();
            let gate = |target: usize| {
                let mut code = save_state(wide);
                code.extend(argument_register(0));
                code.extend(call_register(target, wide));
                code.extend(restore_state(wide));
                code
            };
            let (callee, end) = (0x2000 + prefix.len() + 0x10, 0x2000 + prefix.len());
            let mut expected = gate(0x900);
            expected.extend_from_slice(&prefix[..call]);
            let at = 0x1000 + expected.len();
            expected.push(0xe8);
            expected.extend_from_slice(&i32::try_from(callee.wrapping_sub(at + JUMP_BYTES)).unwrap().to_le_bytes());
            expected.extend(gate(0x950));
            expected.extend(jump_bytes(0x1000 + expected.len(), end).unwrap());
            assert_eq!(code, expected);
            assert!(code.len() <= STUB_SLOT);
        }
    }

    #[test]
    fn a_pass_stub_runs_no_after() {
        let prefix = &[0x89, 0x0a, 0x89, 0x0a, 0x89, 0x0a][..];
        let mut with = Vec::new();
        emit_stub(0x1000, &plan(0x2000, KIND_PASS, prefix), Some(0x900), Some(0x950), false, &mut with).unwrap();
        let mut without = Vec::new();
        emit_stub(0x1000, &plan(0x2000, KIND_PASS, prefix), Some(0x900), None, false, &mut without).unwrap();
        assert_eq!(with.len() - without.len(), surround(KIND_PASS, 0, false).len());
    }

    #[test]
    fn the_filter_mirrors_the_setup_then_tail_jumps_into_the_call() {
        for (wide, prefix, mirror) in
            [(true, &[0x8b, 0xc8, 0xe8, 0xf8, 0x1e, 0x10, 0x00][..], &[0x8b, 0xc8][..]), (false, &[0x50, 0xe8, 0xf2, 0xef, 0x0c, 0x00], &[0x50])]
        {
            let site = plan(0x40_0000, KIND_TRIGGER_DELAY, prefix);
            let (stub_at, gate) = (0x41_0000usize, 0x50_0000usize);
            let mut stub = Vec::new();
            emit_filter(stub_at, &site, gate, wide, &mut stub).unwrap();
            assert!(stub.len() <= STUB_SLOT, "{:?}", (stub.len(), STUB_SLOT));
            // The site's own setup comes first, byte for byte, so a thread stopped between its instructions lands here unchanged.
            assert_eq!(&stub[..mirror.len()], mirror);
            // The stub ends in a jump into the call, not a call: the game's trigger run returns into the game, never into the stub.
            let end = stub.len();
            assert_eq!(stub[end - JUMP_BYTES], 0xe9);
            let call = site.prefix_len - JUMP_BYTES;
            let trigger =
                (site.address + site.prefix_len).wrapping_add(i32::from_le_bytes(prefix[call + 1..call + JUMP_BYTES].try_into().unwrap()) as usize);
            assert_eq!((stub_at + end).wrapping_add(i32::from_le_bytes(stub[end - 4..].try_into().unwrap()) as usize), trigger);
            // The instruction past the site's own call is pushed as the return address right before the jump.
            assert_pushes_the_return(&stub[..end - JUMP_BYTES], site.address + site.prefix_len, wide);
        }
    }

    /// The code ends pushing `ret` with no register touched: `push imm32`, then on x64 the high half over the sign extension.
    fn assert_pushes_the_return(code: &[u8], ret: usize, wide: bool) {
        let ret = ret as u64;
        if wide {
            let tail = &code[code.len() - 13..];
            assert_eq!(tail[0], 0x68);
            assert_eq!(u32::from_le_bytes(tail[1..5].try_into().unwrap()), ret as u32);
            assert_eq!(&tail[5..9], &[0xc7, 0x44, 0x24, 0x04]);
            assert_eq!(u32::from_le_bytes(tail[9..13].try_into().unwrap()), (ret >> 32) as u32);
        } else {
            let tail = &code[code.len() - 5..];
            assert_eq!(tail[0], 0x68);
            assert_eq!(u32::from_le_bytes(tail[1..].try_into().unwrap()) as u64, ret);
        }
    }

    #[test]
    fn a_closing_call_is_entered_with_the_games_return_address() {
        // mov [rdx+rcx+1], al; call rel32.
        let prefix = &[0x88, 0x44, 0x0a, 0x01, 0xe8, 0x2e, 0x29, 0xf3, 0xff][..];
        let site = plan(0x7ff6_1000, KIND_PASS, prefix);
        let stub_at = 0x7ff6_0000usize;
        let mut stub = Vec::new();
        emit_stub(stub_at, &site, Some(0x7ff0_0000), None, true, &mut stub).unwrap();
        assert!(stub.len() <= STUB_SLOT);
        let surround = surround(KIND_PASS, 0, true).len();
        assert_eq!(&stub[surround..surround + 4], &prefix[..4]);
        let end = stub.len();
        assert_eq!(stub[end - JUMP_BYTES], 0xe9);
        let callee = (site.address + site.prefix_len).wrapping_add(i32::from_le_bytes(prefix[5..9].try_into().unwrap()) as usize);
        assert_eq!((stub_at + end).wrapping_add(i32::from_le_bytes(stub[end - 4..].try_into().unwrap()) as usize), callee);
        assert_pushes_the_return(&stub[..end - JUMP_BYTES], site.address + site.prefix_len, true);
        assert_eq!(end, surround + 4 + 13 + JUMP_BYTES);
    }

    /// Builds a filter stub around a synthetic site whose call targets a gate-filtered return value, runs it, and reads
    /// the value the trigger saw back out: a balanced stack and the right register carry it from the game's accumulator,
    /// through the gate, into the call, and back to the game's return address.
    #[cfg(all(test, windows))]
    #[test]
    fn a_filter_stub_filters_the_value_and_returns_through_the_games_address() {
        use crate::instruction::WIDE;
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, VirtualProtect, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let region = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(region, 0);
            let put = |off: usize, bytes: &[u8]| std::ptr::copy_nonoverlapping(bytes.as_ptr(), (region + off) as *mut u8, bytes.len());
            // gate: eax = ecx + 1000; ret -- the gate reads its argument in ecx, as the stub leaves it.
            let gate = region;
            put(0, &[0x8d, 0x81, 0xe8, 0x03, 0x00, 0x00, 0xc3]);
            // trigger: returns the value the stub handed the call, so the test can read what it saw.
            let trigger = region + 0x020;
            put(0x020, if WIDE { &[0x89, 0xc8, 0xc3][..] } else { &[0x8b, 0x44, 0x24, 0x04, 0xc3] });
            // after: the game's own instruction past the call, where the trigger returns.
            let after = region + 0x040;
            put(0x040, if WIDE { &[0xc3][..] } else { &[0x83, 0xc4, 0x04, 0xc3] });
            let setup: &[u8] = if WIDE { &[0x8b, 0xc8] } else { &[0x50] };
            let site = after - (setup.len() + JUMP_BYTES);
            let relative = (trigger as isize - after as isize) as i32;
            let prefix = [setup, &[0xe8], &relative.to_le_bytes()].concat();
            let entry = region + 0x080;
            // The harness leaves the value in the accumulator, as the game's own code does at the site.
            let shim: &[u8] = if WIDE { &[0x89, 0xc8] } else { &[0x8b, 0x44, 0x24, 0x04] };
            put(0x080, shim);
            let stub = entry + shim.len();
            let mut code = Vec::new();
            emit_filter(stub, &plan(site, KIND_TRIGGER_DELAY, &prefix), gate, WIDE, &mut code).unwrap();
            std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
            let mut old = 0;
            assert_ne!(VirtualProtect(region as _, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), region as _, 0x1000);
            let run: extern "C" fn(u32) -> u32 = std::mem::transmute(entry);
            assert_eq!(run(7), 1007);
            assert_eq!(run(55), 1055);
            VirtualFree(region as _, 0, MEM_RELEASE);
        }
    }

    /// Patches a synthetic count write the way a mend site is patched and runs it: when the patched write returns, the
    /// count has risen once and the state already stands at what a checkpoint expects, with no other thread involved.
    #[cfg(all(test, windows))]
    #[test]
    fn a_patched_count_write_leaves_the_state_mended_when_it_returns() {
        use crate::instruction::WIDE;
        use bwrapi_layout::{IntegrityLayout, Layout};
        use std::sync::OnceLock;
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, VirtualProtect, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        static CELLS: OnceLock<(usize, IntegrityLayout)> = OnceLock::new();
        member_fn! {
            unsafe fn gate(_kind: u32) {
                let (module, integrity) = CELLS.get().unwrap();
                crate::coexist::mend(*module, integrity);
            }
        }
        unsafe {
            let region = VirtualAlloc(std::ptr::null(), 0x2000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(region, 0);
            let (code, data) = (region, region + 0x1000);
            let mut integrity = Layout::SUPPORTED.into_iter().find(|layout| layout.pointer_bytes == 8).unwrap().integrity;
            (integrity.key_cell, integrity.state_cell, integrity.expected_cell, integrity.state_field) = (0x03, 0x10, 0x20, 0x18);
            let object = data + 0x100;
            let word = std::mem::size_of::<usize>();
            std::ptr::copy_nonoverlapping(0x0506_0708usize.to_le_bytes().as_ptr(), (data + 0x03) as *mut u8, word);
            std::ptr::copy_nonoverlapping(object.to_le_bytes().as_ptr(), (data + 0x10) as *mut u8, word);
            let count = (data + 0x20) as *mut u32;
            count.write_volatile(41);
            CELLS.set((data, integrity)).unwrap();
            // inc dword [count]; ret -- rip-relative on x64, absolute on x86.
            let operand = if WIDE { (count as usize).wrapping_sub(code + 6) as u32 } else { count as u32 };
            let site = [&[0xff, 0x05][..], &operand.to_le_bytes(), &[0xc3]].concat();
            std::ptr::copy_nonoverlapping(site.as_ptr(), code as *mut u8, site.len());
            let plan = plan_at(code, KIND_MEND, 0, &site, WIDE).unwrap();
            assert_eq!(plan.prefix_len, 6);
            let stub = code + 0x100;
            let mut out = Vec::new();
            emit_stub(stub, &plan, None, Some(gate as *const () as usize), WIDE, &mut out).unwrap();
            assert!(out.len() <= STUB_SLOT);
            std::ptr::copy_nonoverlapping(out.as_ptr(), stub as *mut u8, out.len());
            std::ptr::copy_nonoverlapping(jump_bytes(code, stub).unwrap().as_ptr(), code as *mut u8, JUMP_BYTES);
            let mut old = 0;
            assert_ne!(VirtualProtect(code as _, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), code as _, 0x1000);
            let write: extern "C" fn() = std::mem::transmute(code);
            let state = (object + 0x18) as *const u32;
            let mix = crate::coexist::mix(&integrity, 0x0506_0708);
            for rises in 1..=3 {
                write();
                assert_eq!(count.read_volatile(), 41 + rises);
                assert_eq!(state.read_volatile(), (41 + rises) ^ mix);
            }
            VirtualFree(region as _, 0, MEM_RELEASE);
        }
    }

    /// Patches a synthetic function shaped like the game's last refund write: the write closes it with a return, the next
    /// function starts right behind, and a branch skips to that return. Patched from its lead, the write runs between the
    /// gates, the branch still lands on the return and the next function is untouched.
    #[cfg(all(test, windows))]
    #[test]
    fn a_patched_write_leaves_the_branch_target_and_the_next_function_whole() {
        use crate::instruction::WIDE;
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, VirtualProtect, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let region = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            let data = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(region != 0 && data != 0);
            let put = |off: usize, bytes: &[u8]| std::ptr::copy_nonoverlapping(bytes.as_ptr(), (region + off) as *mut u8, bytes.len());
            let cell = data + 0x30;
            // A gate copies the cell into its slot.
            let gate = |slot: usize| -> Vec<u8> {
                if WIDE {
                    [&[0x48, 0xb8][..], &(cell as u64).to_le_bytes(), &[0x8b, 0x10, 0x48, 0xb8], &(slot as u64).to_le_bytes(), &[0x89, 0x10, 0xc3]]
                        .concat()
                } else {
                    [&[0x8b, 0x15][..], &(cell as u32).to_le_bytes(), &[0x89, 0x15], &(slot as u32).to_le_bytes(), &[0xc3]].concat()
                }
            };
            let (before, after) = (region, region + 0x40);
            put(0, &gate(data));
            put(0x40, &gate(data + 4));
            // (cell base, value, skip): ecx = base, eax = value, edx = skip; then test edx, edx; jne to the return;
            // sar eax, 2; add [rcx+0x30], eax; ret; and the next function: mov eax, 0x1234; ret.
            let arguments: &[u8] =
                if WIDE { &[0x89, 0xd0, 0x44, 0x89, 0xc2] } else { &[0x8b, 0x4c, 0x24, 0x04, 0x8b, 0x44, 0x24, 0x08, 0x8b, 0x54, 0x24, 0x0c] };
            let body = [0x85, 0xd2, 0x75, 0x06, 0xc1, 0xf8, 0x02, 0x01, 0x41, 0x30, 0xc3, 0xb8, 0x34, 0x12, 0x00, 0x00, 0xc3];
            let function = region + 0x100;
            put(0x100, &[arguments, &body].concat());
            let next = function + arguments.len() + 11;
            let site = function + arguments.len() + 4;
            let code = std::slice::from_raw_parts(site as *const u8, 13);
            assert!(plan_at(site + 3, 2, 0, code.get(3..).unwrap(), WIDE).is_none());
            let plan = plan_at(site, 2, 3, code, WIDE).unwrap();
            let stub = region + 0x200;
            let mut out = Vec::new();
            emit_stub(stub, &plan, Some(before), Some(after), WIDE, &mut out).unwrap();
            std::ptr::copy_nonoverlapping(out.as_ptr(), stub as *mut u8, out.len());
            std::ptr::copy_nonoverlapping(jump_bytes(site, stub).unwrap().as_ptr(), site as *mut u8, JUMP_BYTES);
            let mut old = 0;
            assert_ne!(VirtualProtect(region as _, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), region as _, 0x1000);
            let refund: extern "C" fn(usize, i32, i32) = std::mem::transmute(function);
            let next: extern "C" fn() -> u32 = std::mem::transmute(next);
            let read = |at: usize| (at as *const i32).read_volatile();
            (cell as *mut i32).write_volatile(100);
            refund(data, 8, 0);
            assert_eq!((read(data), read(data + 4), read(cell)), (100, 102, 102));
            (data as *mut i32).write_volatile(0);
            (data as *mut i32).add(1).write_volatile(0);
            refund(data, 8, 1);
            assert_eq!((read(data), read(data + 4), read(cell)), (0, 0, 102));
            assert_eq!(next(), 0x1234);
            VirtualFree(region as _, 0, MEM_RELEASE);
            VirtualFree(data as _, 0, MEM_RELEASE);
        }
    }
}
