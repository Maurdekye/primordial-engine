//! The guest's side of a batch (docs/spec/logic.md 3.3): the batch area, column access, the per-row context with
//! its commands, and what [`script!`](crate::script!) exports. All of the SDK's `unsafe` is in this file; a script
//! crate is `forbid(unsafe_code)` (4.1). The host trusts none of it, so pe-logic treats only the columns it compared
//! after a call as unchanged (3.3a (c)).
//!
//! **What a script does on an object can't depend on the rows beside it** (4.1b). So whatever holds more than one row is
//! out of its reach: only the macros name it, through `__pe_own`, and pe-logic's `own_files` refuses that name in a
//! script. What a script may name is listed in [`guest`](crate::guest). And [`system!`](crate::system!) hands each row to
//! the body as a copy in one place, since safe code can read an address.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::component::{Component, Field, ObjectId};
use crate::layout::{
    Access, BATCH_ALIGN, BatchHeader, COMMAND_HEADER, Command, Context, FieldKind, HEADER_BYTES, MARK_BYTES,
    MARK_CMD_AT, MAX_BOUND, MAX_VALUE_BYTES, VALUES_BYTES, status,
};
use crate::manifest::{self, SystemInfo};
use crate::space::{Offset, Pos};

/// The batch area's size. The host splits a system's objects into batches that fit.
pub const BATCH_BYTES: usize = 256 << 10;

#[repr(C, align(16))]
struct Area([u8; BATCH_BYTES]);

static mut AREA: Area = Area([0; BATCH_BYTES]);

const MANIFEST_BYTES: usize = 16 << 10;
static mut MANIFEST: [u8; MANIFEST_BYTES] = [0; MANIFEST_BYTES];

/// Set while [`run`] lends the area out. `run` is safe to call, so a script's own code can: a second borrow of the area
/// is refused. A trap leaves it set, and the host resets the instance before it runs again.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// One system: its declaration and the function that runs it over a batch.
#[derive(Clone, Copy)]
pub struct System {
    pub info: SystemInfo,
    pub run: fn(BatchArea<'_>) -> i32,
}

/// A batch: the header, the object ids and the bound columns, checked to lie inside the area without overlapping.
pub struct Batch<'a> {
    area: *mut u8,
    len: usize,
    header: BatchHeader,
    info: &'a SystemInfo,
    sizes: [u32; MAX_BOUND],
    /// The written columns already handed out, one bit each: each goes out once.
    taken: u32,
    /// A command of the row that runs didn't fit.
    full: bool,
    /// A command didn't fit whose giver isn't told so ([`Ctx::set`]).
    untold: bool,
    _area: core::marker::PhantomData<&'a mut [u8]>,
}

fn region(off: u32, bytes: u64, len: usize) -> Option<(u64, u64)> {
    let a = off as u64;
    let b = a.checked_add(bytes)?;
    (a >= HEADER_BYTES as u64 && b <= len as u64).then_some((a, b))
}

impl<'a> Batch<'a> {
    /// Check the header against the area and the system's bound components (their row sizes in `sizes`).
    pub fn new(area: BatchArea<'a>, info: &'a SystemInfo, sizes: &[u32]) -> Result<Batch<'a>, i32> {
        let area = area.0;
        if area.len() < HEADER_BYTES
            || !(area.as_ptr() as usize).is_multiple_of(BATCH_ALIGN)
            || sizes.len() != info.bound.len()
            || sizes.len() > MAX_BOUND
        {
            return Err(status::BAD_BATCH);
        }
        let header = BatchHeader::from_bytes(area[..HEADER_BYTES].try_into().expect("checked above"));
        let n = header.n as u64;
        let mut regions: [(u64, u64); MAX_BOUND + 3] = [(0, 0); MAX_BOUND + 3];
        regions[0] = region(header.ids, n * 16, area.len()).ok_or(status::BAD_BATCH)?;
        regions[1] = region(header.cmd, header.cmd_cap as u64, area.len()).ok_or(status::BAD_BATCH)?;
        let mut sz = [0u32; MAX_BOUND];
        for (k, &s) in sizes.iter().enumerate() {
            let off = header.columns[k];
            if !(off as usize).is_multiple_of(BATCH_ALIGN) {
                return Err(status::BAD_BATCH);
            }
            regions[2 + k] = region(off, n * s as u64, area.len()).ok_or(status::BAD_BATCH)?;
            sz[k] = s;
        }
        let mut used = 2 + sizes.len();
        if header.marks != 0 {
            if !(header.marks as usize).is_multiple_of(8) {
                return Err(status::BAD_BATCH);
            }
            regions[used] = region(header.marks, n * MARK_BYTES as u64, area.len()).ok_or(status::BAD_BATCH)?;
            used += 1;
        }
        let used = &regions[..used];
        for (i, a) in used.iter().enumerate() {
            for b in &used[i + 1..] {
                if a.0 < b.1 && b.0 < a.1 {
                    return Err(status::BAD_BATCH);
                }
            }
        }
        if !(header.ids as usize).is_multiple_of(4) || !(header.cmd as usize).is_multiple_of(8) {
            return Err(status::BAD_BATCH);
        }
        Ok(Batch {
            area: area.as_mut_ptr(),
            len: area.len(),
            header,
            info,
            sizes: sz,
            taken: 0,
            full: false,
            untold: false,
            _area: core::marker::PhantomData,
        })
    }

    pub fn n(&self) -> usize {
        self.header.n as usize
    }

    /// Where `C` is among the bound components. By the type's real size: a script can write [`Component`] by hand, with
    /// any `SIZE` it likes.
    fn index<C: Component>(&self, access: Access) -> Result<usize, i32> {
        let k = self.info.bound.iter().position(|(name, _)| *name == C::NAME).ok_or(status::BAD_BATCH)?;
        if self.info.bound[k].1 != access || self.sizes[k] as usize != size_of::<C>() {
            return Err(status::BAD_BATCH);
        }
        Ok(k)
    }

    /// The column of a component the system reads, as a shared slice.
    pub fn read<C: Component>(&self) -> Result<&'a [C], i32> {
        let k = self.index::<C>(Access::Read)?;
        let off = self.header.columns[k] as usize;
        // SAFETY: `new` checked that [off, off + n * size) is inside the area, 16-aligned (C's alignment is at most
        // 16 for the field kinds), and overlaps no other column, the ids or the commands. The host wrote valid rows
        // (it validates every row the store holds). The area is borrowed for 'a.
        Ok(unsafe { core::slice::from_raw_parts(self.area.add(off).cast::<C>(), self.n()) })
    }

    /// A pure link's input read through a reference: bound component `k`'s row, or `None` when the reference names no
    /// object, or one without the component. (By index, since the link may bind the same component on its own object.)
    pub fn followed<C: Component>(&self, k: usize) -> Result<Option<&'a C>, i32> {
        let bound = self.info.bound.get(k).ok_or(status::BAD_BATCH)?;
        let through = self.info.through.get(k).copied().flatten();
        if *bound != (C::NAME, Access::Read)
            || through.is_none()
            || self.sizes[k] as usize != size_of::<C>()
            || self.n() != 1
        {
            return Err(status::BAD_BATCH);
        }
        const { assert!(MAX_BOUND <= 16) };
        // SAFETY: `new` checked that the ids' 16 bytes and the column's one row are inside the area, the column 16-aligned
        // and overlapping no other region. For a link the ids' first bytes say which rows are there (k < MAX_BOUND, which
        // is at most 16). The host wrote a valid row, or zeros, which no reference is given to when the row isn't there.
        unsafe {
            if *self.area.add(self.header.ids as usize + k) != 1 {
                return Ok(None);
            }
            Ok(Some(&*self.area.add(self.header.columns[k] as usize).cast::<C>()))
        }
    }

    /// The column of a component the system writes. Each goes out once; a second request is refused.
    pub fn write<C: Component>(&mut self) -> Result<&'a mut [C], i32> {
        let k = self.index::<C>(Access::Write)?;
        if self.taken & (1 << k) != 0 {
            return Err(status::BAD_BATCH);
        }
        self.taken |= 1 << k;
        let off = self.header.columns[k] as usize;
        // SAFETY: as for `read`; the bound names are distinct (the system! macro's list, checked by the host), so
        // no two columns overlap, and `taken` hands each written column out once, so no two slices alias.
        Ok(unsafe { core::slice::from_raw_parts_mut(self.area.add(off).cast::<C>(), self.n()) })
    }

    /// The context for row `row`; commands go into the batch's command buffer.
    pub fn ctx(&mut self, row: usize) -> Ctx<'_, 'a> {
        assert!(row < self.n(), "row out of range");
        let ids = self.header.ids as usize;
        let mut id = [0u8; 16];
        // SAFETY: the ids region was checked in `new`, and row < n.
        let src = unsafe { core::slice::from_raw_parts(self.area.add(ids + row * 16), 16) };
        id.copy_from_slice(src);
        Ctx { batch: self, me: ObjectId(id), row: row as u32 }
    }

    /// Notes that row `row`'s body begins: the fuel left ([`crate::layout::Mark`]). Returns how far the commands got so
    /// far, for [`Batch::again`].
    #[inline(always)]
    pub fn begin(&mut self, row: usize) -> u32 {
        (self.full, self.untold) = (false, false);
        if self.header.marks != 0 {
            assert!(row < self.n(), "row out of range");
            // SAFETY: the marks were checked in `new`, 8-aligned and overlapping nothing, and row < n.
            unsafe { host::mark(self.area.add(self.header.marks as usize + row * MARK_BYTES).cast()) };
        }
        self.header.cmd_len
    }

    /// Whether the row that ran has to run again, as the first of a new call: a command of it didn't fit, but only because of
    /// those of the rows before it, which take up `before`. Its own are taken back.
    #[inline(always)]
    pub fn again(&mut self, before: u32) -> bool {
        let again = self.full && before > 0 && self.header.marks != 0;
        if again {
            self.header.cmd_len = before;
        }
        again
    }

    /// Whether the row that ran lacks room for a command, and wasn't told.
    #[inline(always)]
    pub fn untold(&self) -> bool {
        self.untold
    }

    /// Notes that row `row` is done, and how far the commands got.
    #[inline(always)]
    pub fn end(&mut self, row: usize) {
        if self.header.marks != 0 {
            assert!(row < self.n(), "row out of range");
            // SAFETY: as in `begin`.
            unsafe {
                let mark = self.area.add(self.header.marks as usize + row * MARK_BYTES);
                host::mark(mark.add(8).cast());
                mark.add(MARK_CMD_AT).cast::<u32>().write(self.header.cmd_len.to_le());
            }
        }
    }

    fn push_command(&mut self, kind: Command, parts: &[&[u8]]) -> bool {
        let payload: usize = parts.iter().map(|p| p.len()).sum();
        let rec = (COMMAND_HEADER + payload).div_ceil(8) * 8;
        let at = self.header.cmd_len as usize;
        if at + rec > self.header.cmd_cap as usize {
            self.full = true;
            return false;
        }
        let base = self.header.cmd as usize + at;
        debug_assert!(base + rec <= self.len);
        // SAFETY: inside the command region checked in `new`, which overlaps no column.
        let dst = unsafe { core::slice::from_raw_parts_mut(self.area.add(base), rec) };
        dst[..4].copy_from_slice(&(kind as u32).to_le_bytes());
        dst[4..8].copy_from_slice(&(payload as u32).to_le_bytes());
        let mut p = 8;
        for part in parts {
            dst[p..p + part.len()].copy_from_slice(part);
            p += part.len();
        }
        dst[p..].fill(0);
        self.header.cmd_len += rec as u32;
        true
    }

    /// Write the command length back into the header, for the host. Its status: a command that didn't fit and said so to
    /// nobody faults the call.
    pub fn finish(&mut self) -> i32 {
        let off = crate::layout::CMD_LEN_AT;
        // SAFETY: the header is the first HEADER_BYTES of the area.
        let dst = unsafe { core::slice::from_raw_parts_mut(self.area.add(off), 4) };
        dst.copy_from_slice(&self.header.cmd_len.to_le_bytes());
        if self.untold { status::COMMANDS_FULL } else { status::OK }
    }
}

/// What a system's body may ask for one row.
pub struct Ctx<'c, 'a> {
    batch: &'c mut Batch<'a>,
    me: ObjectId,
    row: u32,
}

/// One nearby object, in order of world-space distance, with ties broken by object id.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Near {
    pub id: ObjectId,
    pub offset: crate::space::Offset<crate::space::Own>,
    /// World-space distance in metres.
    pub dist: f32,
}

const _: () = assert!(core::mem::size_of::<Near>() == crate::layout::NEAR_BYTES);

/// How a search goes ([`Ctx::near_with`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Search {
    /// Whether it also finds what is switched off: objects that are, themselves or by what is above them, and objects on
    /// which only the component that is searched for is off.
    pub include_disabled: bool,
}

/// The status a command that did not fit leaves; the call faults with it (3.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full;

impl Ctx<'_, '_> {
    /// The domain's step, counted over every time it was open: a saved domain goes on where it was closed, and the time
    /// in between doesn't count. To wait, store the step at which to go on, or, on an object that may be taken to another
    /// domain, how many steps are left: another domain's count is another number.
    pub fn frame(&self) -> u64 {
        self.batch.header.frame
    }

    pub fn rate_hz(&self) -> u32 {
        self.batch.header.rate_hz
    }

    /// [`Ctx::frame`] in seconds, exact to far less than a step for as long as a domain can be played.
    pub fn time(&self) -> f64 {
        let r = self.batch.header.rate_hz.max(1) as u64;
        (self.batch.header.frame / r) as f64 + (self.batch.header.frame % r) as f64 / r as f64
    }

    /// [`Ctx::time`] as an `f32`, for short effects. It grows coarse as a domain is played: after 36 hours it moves in
    /// steps of 1/128 s, after 12 days of 1/16 s. Use [`Ctx::time`] for anything that has to stay smooth.
    pub fn time_s(&self) -> f32 {
        let r = self.batch.header.rate_hz.max(1) as u64;
        (self.batch.header.frame / r) as f32 + (self.batch.header.frame % r) as f32 / r as f32
    }

    /// Whether a pure link that drives something this system reads is behind: it is due on more objects than may run in
    /// one step, and some still wait for their turn (3.7). Their fields hold what stood there before, in most cases the
    /// value the link gave last. It says nothing of a link that runs after this system.
    pub fn late(&self) -> bool {
        self.batch.header.late != 0
    }

    /// The bound object.
    pub fn me(&self) -> ObjectId {
        self.me
    }

    /// 64 bits of the domain's stream for (frame, system, this object, `stream`). A pure function: the same stream
    /// gives the same bits within a frame, so take each draw from its own stream number.
    pub fn rand(&mut self, stream: u32) -> u64 {
        host::rand(&self.me.0, stream)
    }

    fn other_index<C: Component>(&self) -> u32 {
        self.batch
            .info
            .reads_other
            .iter()
            .position(|&name| name == C::NAME)
            .expect("component must be declared in reads") as u32
    }

    /// Read a declared component from an object in the system's input snapshot.
    pub fn get<C: Component>(&self, object: ObjectId) -> Option<C> {
        host::get(self.other_index::<C>(), object, &self.me)
    }

    /// Draw this row's object at `placement` in the display frame, instead of where the simulation has it (logic.md 7.5).
    /// The system declares `draws: true`. Only the picture moves: what the object touches, and what others see, doesn't.
    /// What is under the object follows it. It holds for the frame, so a system that stops calling this lets it go back.
    pub fn draw(&mut self, placement: Placement) -> Result<(), Full> {
        let mut p = [0u8; crate::layout::DRAW_LEN];
        p[..4].copy_from_slice(&self.row.to_le_bytes());
        p[4..8].copy_from_slice(&placement.space.to_le_bytes());
        p[8..24].copy_from_slice(&placement.of.0);
        let (chunk, local) = placement.at.to_root_row();
        put_pos(&mut p[24..72], chunk, local);
        put_f32s(&mut p[72..84], &placement.offset);
        put_f32s(&mut p[84..100], &placement.rotation);
        put_f32s(&mut p[100..112], &placement.scale);
        if self.batch.push_command(Command::Draw, &[&p]) { Ok(()) } else { Err(Full) }
    }

    /// Who is in the session, in key order (logic.md 7.5). The system declares `members: true`.
    pub fn members(&self) -> Members {
        Members { list: 0, next: 0 }
    }

    /// Who is here now and wasn't at the last step (a local script's: when this system last ran), in key order. A
    /// script told only by this misses a change made while it wasn't running; [`Ctx::members`] never does.
    pub fn joined(&self) -> Members {
        Members { list: 1, next: 0 }
    }

    /// Who was here then and isn't now, as [`Ctx::joined`].
    pub fn left(&self) -> Members {
        Members { list: 2, next: 0 }
    }

    /// The player whose machine this is (a local script; logic.md 7.5). Using it makes the whole script local: it runs
    /// on each player's own machine and writes only that player's own values.
    pub fn local_user(&self) -> crate::component::MemberKey {
        crate::component::MemberKey(host::local_user())
    }

    /// Seconds from the moment this system last ran for to the moment it runs for now, at most 0.25 (a local script).
    /// It differs between players, with their displays.
    pub fn elapsed_s(&self) -> f32 {
        host::elapsed()
    }

    /// [`Ctx::get`], with each per-player field as a shared script reads it (the latest published value, or its
    /// selector's), not as this player's own (a local script).
    pub fn published<C: Component>(&self, object: ObjectId) -> Option<C> {
        host::get_published(self.other_index::<C>(), object)
    }

    /// Runs another script's method on `object`, now, and gives its result (logic.md 3.8). [`methods_of!`] declares the
    /// method, and the system lists it in `calls:`. It runs with that script's own rights, and what it writes lands with
    /// this system's own writes; [`Ctx::get`] sees it at once, while `me` and [`Ctx::near`] keep what they had.
    ///
    /// An error isn't a fault: nothing was written, and this system goes on. The method's running time counts as this
    /// system's.
    ///
    /// [`methods_of!`]: crate::methods_of!
    pub fn call<M: Method>(&mut self, _: M, object: ObjectId, args: M::Args) -> Result<M::Out, CallError> {
        let slot = self.slot_of::<M>();
        let (mut a, mut r) = ([0; MAX_VALUE_BYTES as usize], [0; MAX_VALUE_BYTES as usize]);
        let (a, r) = (&mut a[..size_of_values(M::Args::KINDS)], &mut r[..size_of_values(M::Results::KINDS)]);
        args.put(a);
        match CallError::of(host::call(slot, object, a, r, &self.me)) {
            None => Ok(M::out(M::Results::take(r).expect("the host checked the results"))),
            Some(e) => Err(e),
        }
    }

    /// Has another script's method run on `object`, now, and gives nothing back, whatever comes of it: the natural way for a
    /// button to open a gate. What the method does goes on that object's account, and if it breaks, only its own script stops
    /// there. Unlike [`Ctx::call`] it also works where the object is far away or nobody is, and then happens there.
    pub fn tell<M: Method>(&mut self, _: M, object: ObjectId, args: M::Args) {
        let mut a = [0; MAX_VALUE_BYTES as usize];
        let a = &mut a[..size_of_values(M::Args::KINDS)];
        args.put(a);
        host::tell(self.slot_of::<M>(), object, a, &self.me);
    }

    fn slot_of<M: Method>(&self) -> u32 {
        let slot = self.batch.info.calls.iter().position(|c| {
            (c.alias, c.method) == (M::ALIAS, M::NAME) && (c.args, c.results) == (M::CALL.args, M::CALL.results)
        });
        slot.expect("a method must be declared in calls") as u32
    }

    /// Find nearby objects with a declared component, excluding this row's object, and what is switched off.
    /// Offsets are in this object's space. The host writes at most 256 results.
    pub fn near<'r, C: Component>(&self, radius: f32, out: &'r mut [Near]) -> &'r [Near] {
        self.near_with::<C>(radius, Search::default(), out)
    }

    /// [`Ctx::near`] with a choice: `Search { include_disabled: true }` finds what is switched off, too.
    pub fn near_with<'r, C: Component>(&self, radius: f32, how: Search, out: &'r mut [Near]) -> &'r [Near] {
        let n = host::near(self.other_index::<C>(), self.me, radius, how, out);
        &out[..n]
    }

    /// Sets fields of component `C` on `object`, another one or this one: `f` gets the row and changes it. The system lists `C`
    /// with the fields it sets: `sets: [Door { mut angle }]`. Those alone are taken from the row, and one without `mut` is only
    /// read; any other reads as zero.
    ///
    /// The object must carry this script's tag. That it is switched off, or in a folder, doesn't matter. `f` sees the row as it
    /// was when this system's call began, and the fields are set right after the call. If two set the same field, the later
    /// one counts: so two rows of one system that both turn a lamp on or off turn it once.
    ///
    /// A wrong object is no fault: the answer says why nothing happened. A value the world doesn't allow is one.
    pub fn set<C: Component>(&mut self, object: ObjectId, f: impl FnOnce(&mut C)) -> Result<(), SetError> {
        let sets = self.batch.info.sets;
        let slot = sets.iter().position(|(n, _)| *n == C::NAME).expect("component must be declared in sets") as u32;
        let mut row = host::for_set::<C>(slot, self.me, object)?;
        f(&mut row);
        // SAFETY: as in `create`: a repr(C) component of plain field types, without padding.
        let bytes = unsafe { core::slice::from_raw_parts((&raw const row).cast::<u8>(), C::SIZE as usize) };
        let me = self.row.to_le_bytes();
        if !self.batch.push_command(Command::Set, &[&me, &slot.to_le_bytes(), &object.0, bytes]) {
            self.batch.untold = true;
        }
        Ok(())
    }

    /// Whether `object` is there and switched on, by itself and by all above it. What is off is read and changed by its id as
    /// ever, but does nothing in the world.
    pub fn is_on(&self, object: ObjectId) -> bool {
        host::is_on(object, -1, &self.me)
    }

    /// Whether `object` is on and has component `C`, which is on, too. `C` is one of the system's `reads`.
    pub fn has_on<C: Component>(&self, object: ObjectId) -> bool {
        host::is_on(object, self.other_index::<C>() as i32, &self.me)
    }

    /// How many more objects this script could make in this step, as this system began to run (4.4): what it may make in a
    /// step, less what it has, and no more than the world has room for, or in a domain where that goes by parts, the part
    /// this object is in. What this run itself makes isn't taken off, and
    /// what others make before its commands apply isn't known yet. A [`Ctx::create`] or [`Ctx::copy`] past it does
    /// nothing, without a fault, and the script's author is told. 0 for a system that doesn't declare `creates`.
    pub fn room(&self) -> u32 {
        host::room(&self.me)
    }

    /// Create an object from a template component's row (3.3 step 3, the `creates` command; 3.3a (a)). One there is no
    /// room for isn't made ([`Ctx::room`]).
    pub fn create<C: Component>(&mut self, row: &C) -> Result<(), Full> {
        let name = C::NAME.as_bytes();
        // SAFETY: C is a repr(C) component of plain field types; reading its bytes is reading initialized memory
        // except padding, which component! layouts do not have (the store refuses padded layouts).
        let bytes = unsafe { core::slice::from_raw_parts((row as *const C).cast::<u8>(), size_of::<C>()) };
        let len = (name.len() as u32).to_le_bytes();
        let row_index = self.row.to_le_bytes();
        if self.batch.push_command(Command::Create, &[&row_index, &len, name, bytes]) { Ok(()) } else { Err(Full) }
    }

    pub fn destroy(&mut self, id: ObjectId) -> Result<(), Full> {
        let row = self.row.to_le_bytes();
        if self.batch.push_command(Command::Destroy, &[&id.0, &row, &[0; 4]]) { Ok(()) } else { Err(Full) }
    }

    /// Emit event `index` of the system's `emits` list with its bytes.
    pub fn emit(&mut self, index: u32, bytes: &[u8]) -> Result<(), Full> {
        let parts: [&[u8]; 3] = [&self.row.to_le_bytes(), &index.to_le_bytes(), bytes];
        if self.batch.push_command(Command::Emit, &parts) { Ok(()) } else { Err(Full) }
    }

    /// Copy `source` and everything beneath it as a new root at `at`, turned by `rot` (a unit quaternion `[x, y, z,
    /// w]`), every dynamic body of the copy starting with `linear` (m/s) and `angular` (rad/s), in the world frame
    /// (the `creates` command; world-model.md 7.9). Each body spins about its own centre of mass. The copy carries the
    /// script's tag, so the script can destroy it. For now the source must be inert (under a template folder); a
    /// source that is gone, held or live, or a copy past the world's limits, is refused without a fault. So is one with more
    /// objects than there is room for ([`Ctx::room`]).
    pub fn copy(
        &mut self,
        source: ObjectId,
        at: Pos,
        rot: [f32; 4],
        linear: [f32; 3],
        angular: [f32; 3],
    ) -> Result<(), Full> {
        let (chunk, local) = at.to_root_row();
        let mut p = [0u8; crate::layout::COPY_LEN];
        p[..4].copy_from_slice(&self.row.to_le_bytes());
        p[8..24].copy_from_slice(&source.0);
        put_pos(&mut p[24..72], chunk, local);
        put_f32s(&mut p[72..88], &rot);
        put_f32s(&mut p[88..100], &linear);
        put_f32s(&mut p[100..112], &angular);
        if self.batch.push_command(Command::Copy, &[&p]) { Ok(()) } else { Err(Full) }
    }

    /// Set dynamic body `object`'s velocity: `linear` in m/s and `angular` in rad/s, world frame, at its centre of
    /// mass (the `physics` command). Its speed must stay within 400 m/s and its spin within an eighth of a turn per
    /// frame. An object that is gone or held is refused without a fault. So is one that is switched off, or whose `Body` is: it
    /// has no body then, and gets none of this when it is on again. Ask [`Ctx::is_on`] first.
    pub fn set_velocity(&mut self, object: ObjectId, linear: [f32; 3], angular: [f32; 3]) -> Result<(), Full> {
        let mut p = [0u8; crate::layout::VELOCITY_LEN];
        p[..16].copy_from_slice(&object.0);
        put_f32s(&mut p[16..28], &linear);
        put_f32s(&mut p[28..40], &angular);
        if self.batch.push_command(Command::SetVelocity, &[&p]) { Ok(()) } else { Err(Full) }
    }

    /// Put player body `body`'s feet at `feet`, at rest, its hands with it and its heading unchanged (the `physics`
    /// command; world-model.md 8.2). A body that is gone is refused without a fault. So is any body but the guest's own on an
    /// object a guest made, and in a script a guest added.
    pub fn place_player(&mut self, body: ObjectId, feet: Pos) -> Result<(), Full> {
        let (chunk, local) = feet.to_root_row();
        let mut p = [0u8; crate::layout::PLACE_LEN];
        p[..16].copy_from_slice(&body.0);
        put_pos(&mut p[16..64], chunk, local);
        p[64..68].copy_from_slice(&self.row.to_le_bytes());
        if self.batch.push_command(Command::PlacePlayer, &[&p]) { Ok(()) } else { Err(Full) }
    }
}

/// Why [`Ctx::set`] did nothing. It is the same on every machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SetError {
    /// The object is gone, or was made only in this call.
    Gone,
    /// It has no such component.
    Missing,
    /// This script isn't on it: only an object that carries its tag can be set.
    NotMarked,
    /// A guest made the object this script runs on, and somebody else that one.
    NotYours,
}

impl SetError {
    #[cfg(target_arch = "wasm32")]
    fn of(status: i32) -> Option<SetError> {
        use crate::layout::set;
        Some(match status {
            set::OK => return None,
            set::MISSING => SetError::Missing,
            set::NOT_MARKED => SetError::NotMarked,
            set::NOT_YOURS => SetError::NotYours,
            _ => SetError::Gone,
        })
    }
}

/// Why a method didn't run ([`Ctx::call`]). It is the same on every machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError {
    /// The object is gone, doesn't run the method's script, or lacks a component the method uses.
    Gone,
    /// The script isn't running in this world, or has no such method with these arguments and result.
    NoMethod,
    /// The script is stopped by a fault, in this call or before it.
    Stopped,
    /// The method writes a component of this object that this system, or one that called it, writes too.
    Busy,
    /// The scripts call each other in a circle.
    Circle,
    /// Too many scripts call each other, one inside the other.
    TooDeep,
    /// The object is switched off or lies in a folder, where no script runs; or only the method's script is off there, or a
    /// component of its own that the method uses. Reading and changing the object otherwise works.
    Off,
}

impl CallError {
    fn of(status: i32) -> Option<CallError> {
        use crate::layout::call;
        Some(match status {
            call::OK => return None,
            call::GONE => CallError::Gone,
            call::STOPPED => CallError::Stopped,
            call::BUSY => CallError::Busy,
            call::CIRCLE => CallError::Circle,
            call::TOO_DEEP => CallError::TooDeep,
            call::OFF => CallError::Off,
            _ => CallError::NoMethod,
        })
    }
}

/// A method's arguments or results: a tuple of [`Field`]s.
pub trait Values: Copy {
    const KINDS: manifest::Values;
    /// Each value's bytes in turn, into exactly the space they fill.
    fn put(&self, out: &mut [u8]);
    fn take(bytes: &[u8]) -> Option<Self>;
}

/// The bytes `v` fills.
pub const fn size_of_values(v: manifest::Values) -> usize {
    let (mut i, mut bytes) = (0, 0);
    while i < v.len() {
        bytes += v[i].0.size() as usize * v[i].1 as usize;
        i += 1;
    }
    bytes
}

/// `v`'s kinds, once they are known to fit; otherwise the method doesn't build.
pub const fn fitting(v: manifest::Values) -> manifest::Values {
    assert!(
        size_of_values(v) <= MAX_VALUE_BYTES as usize,
        "a method's arguments, and its result, take at most 64 bytes"
    );
    v
}

const fn kind_of<F: Field>() -> (FieldKind, u32) {
    assert!(size_of::<F>() == F::KIND.size() as usize * F::COUNT as usize, "a field type is exactly its values");
    (F::KIND, F::COUNT)
}

macro_rules! values {
    ($($t:ident $v:ident)*) => {
        impl<$($t: Field),*> Values for ($($t,)*) {
            const KINDS: manifest::Values = &[$(kind_of::<$t>()),*];

            #[allow(unused_variables, unused_mut, unused_assignments)]
            fn put(&self, out: &mut [u8]) {
                let ($($v,)*) = self;
                let mut at = 0;
                $(
                    let n = size_of::<$t>();
                    $v.encode(&mut out[at..at + n]);
                    at += n;
                )*
            }

            #[allow(unused_variables, unused_mut, unused_assignments)]
            fn take(bytes: &[u8]) -> Option<Self> {
                let mut at = 0;
                $(
                    let $v = $t::decode(bytes.get(at..at + size_of::<$t>())?)?;
                    at += size_of::<$t>();
                )*
                Some(($($v,)*))
            }
        }
    };
}

values!();
values!(A a);
values!(A a B b);
values!(A a B b C c);
values!(A a B b C c D d);
values!(A a B b C c D d E e);
values!(A a B b C c D d E e F f);
values!(A a B b C c D d E e F f G g);
values!(A a B b C c D d E e F f G g H h);

/// Another script's method, as [`methods_of!`](crate::methods_of!) declares it.
pub trait Method {
    const ALIAS: &'static str;
    const NAME: &'static str;
    type Args: Values;
    type Results: Values;
    /// What the caller gets: the one result, or nothing.
    type Out;
    const CALL: manifest::Call = manifest::Call {
        alias: Self::ALIAS,
        method: Self::NAME,
        args: fitting(Self::Args::KINDS),
        results: fitting(Self::Results::KINDS),
    };
    fn out(r: Self::Results) -> Self::Out;
}

/// Where a display frame draws an object ([`Ctx::draw`]; logic.md 7.5).
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    space: u32,
    of: ObjectId,
    at: Pos,
    offset: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
}

impl Placement {
    const STILL: Placement = Placement {
        space: crate::layout::draw_space::OWN,
        of: ObjectId([0; 16]),
        at: crate::space::ORIGIN,
        offset: [0.0; 3],
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0; 3],
    };

    /// Moved from where the frame would draw it anyway, in the object's own space.
    pub fn own(offset: Offset<crate::space::Own>) -> Placement {
        Placement { offset: [offset.x, offset.y, offset.z], ..Placement::STILL }
    }

    /// At a place in the world, unturned.
    pub fn at(at: Pos) -> Placement {
        Placement { space: crate::layout::draw_space::WORLD, at, ..Placement::STILL }
    }

    /// `offset` along the world's axes from where the frame draws `of`, whichever way that is turned.
    pub fn following(of: ObjectId, offset: Offset<crate::space::World>) -> Placement {
        let offset = [offset.x, offset.y, offset.z];
        Placement { space: crate::layout::draw_space::OF_POSITION, of, offset, ..Placement::STILL }
    }

    /// Fixed to where the frame draws `of`, turning with it.
    pub fn attached(of: ObjectId, offset: Offset<crate::space::Target>) -> Placement {
        let offset = [offset.x, offset.y, offset.z];
        Placement { space: crate::layout::draw_space::OF_POSE, of, offset, ..Placement::STILL }
    }

    /// [`Placement::attached`], scaled with it too.
    pub fn attached_scaled(of: ObjectId, offset: Offset<crate::space::Target>) -> Placement {
        Placement { space: crate::layout::draw_space::OF_SCALED, ..Placement::attached(of, offset) }
    }

    /// Turned by a quaternion `[x, y, z, w]`, in the space it is placed in.
    pub fn turned(self, rotation: [f32; 4]) -> Placement {
        Placement { rotation, ..self }
    }

    /// Drawn at `scale` times its own size: 0 hides it.
    pub fn scaled(self, scale: f32) -> Placement {
        Placement { scale: [scale; 3], ..self }
    }
}

/// One of the member lists ([`Ctx::members`]), a key at a time.
#[derive(Clone, Debug)]
pub struct Members {
    list: u32,
    next: u32,
}

impl Iterator for Members {
    type Item = crate::component::MemberKey;

    fn next(&mut self) -> Option<Self::Item> {
        let key = host::member(self.list, self.next)?;
        self.next += 1;
        Some(crate::component::MemberKey(key))
    }
}

/// A `Pos`'s row into 48 bytes: the chunk then the local offset, little-endian.
fn put_pos(dst: &mut [u8], chunk: [i64; 3], local: [f64; 3]) {
    for k in 0..3 {
        dst[8 * k..8 * k + 8].copy_from_slice(&chunk[k].to_le_bytes());
        dst[24 + 8 * k..32 + 8 * k].copy_from_slice(&local[k].to_le_bytes());
    }
}

fn put_f32s(dst: &mut [u8], v: &[f32]) {
    for (k, x) in v.iter().enumerate() {
        dst[4 * k..4 * k + 4].copy_from_slice(&x.to_le_bytes());
    }
}

/// The host functions (ABI v0, pe-logic `abi`). Off wasm32 they are stand-ins, for the SDK's own tests.
mod host {
    use super::{Component, Near, ObjectId, Search};

    #[cfg(target_arch = "wasm32")]
    pub fn get<C: Component>(component: u32, object: ObjectId, by: &ObjectId) -> Option<C> {
        // SAFETY: `read_with` gives a row of `len` writable bytes, and the host reads the 16 bytes at `object` and at `by`.
        read_with(|ptr, len| unsafe { pe_get(component, &object, ptr, len, by) })
    }

    #[cfg(target_arch = "wasm32")]
    pub fn get_published<C: Component>(component: u32, object: ObjectId) -> Option<C> {
        // SAFETY: as `get`.
        read_with(|ptr, len| unsafe { pe_get_published(component, &object, ptr, len) })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn get_published<C: Component>(_: u32, _: ObjectId) -> Option<C> {
        None
    }

    #[cfg(target_arch = "wasm32")]
    pub fn local_user() -> [u8; 32] {
        let mut key = [0u8; 32];
        // SAFETY: the host writes exactly 32 bytes.
        unsafe { pe_local_user(key.as_mut_ptr()) };
        key
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn local_user() -> [u8; 32] {
        [0; 32]
    }

    #[cfg(target_arch = "wasm32")]
    pub fn member(list: u32, index: u32) -> Option<[u8; 32]> {
        let mut key = [0u8; 32];
        // SAFETY: the host writes at most 32 bytes.
        (unsafe { pe_member(list, index, key.as_mut_ptr()) } == 1).then_some(key)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn member(_: u32, _: u32) -> Option<[u8; 32]> {
        None
    }

    #[cfg(target_arch = "wasm32")]
    pub fn call(slot: u32, object: ObjectId, args: &[u8], results: &mut [u8], by: &ObjectId) -> i32 {
        // SAFETY: the host reads the 16 bytes at `object` and at `by`, and `args`, and writes at most `results`.
        unsafe { pe_call(slot, &object, args.as_ptr(), args.len(), results.as_mut_ptr(), results.len(), by) }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn call(_: u32, _: ObjectId, _: &[u8], _: &mut [u8], _: &ObjectId) -> i32 {
        crate::layout::call::NO_METHOD
    }

    #[cfg(target_arch = "wasm32")]
    pub fn for_set<C: Component>(slot: u32, by: ObjectId, object: ObjectId) -> Result<C, super::SetError> {
        let mut status = 0;
        let row = read_with::<C>(|dst, len| {
            // SAFETY: the host reads the 16 bytes at `by` and at `object`, and writes at most the row.
            status = unsafe { pe_for_set(slot, &by, &object, dst, len) };
            (status == crate::layout::set::OK) as i32
        });
        match super::SetError::of(status) {
            Some(e) => Err(e),
            None => Ok(row.expect("the host gives a whole row")),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn for_set<C: Component>(_: u32, _: ObjectId, _: ObjectId) -> Result<C, super::SetError> {
        Err(super::SetError::Gone)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn is_on(object: ObjectId, component: i32, by: &ObjectId) -> bool {
        // SAFETY: a host function with this exact signature; it reads the 16 bytes at `object` and at `by`.
        unsafe { pe_is_on(&object, component, by) != 0 }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn is_on(_: ObjectId, _: i32, _: &ObjectId) -> bool {
        false
    }

    #[cfg(target_arch = "wasm32")]
    pub fn tell(slot: u32, object: ObjectId, args: &[u8], by: &ObjectId) {
        // SAFETY: the host reads the 16 bytes at `object` and at `by`, and `args`.
        unsafe { pe_tell(slot, &object, args.as_ptr(), args.len(), by) }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn tell(_: u32, _: ObjectId, _: &[u8], _: &ObjectId) {}

    #[cfg(target_arch = "wasm32")]
    pub fn room(me: &ObjectId) -> u32 {
        // SAFETY: a host function with this exact signature, which reads the 16 bytes at `me`.
        unsafe { pe_room(me) as u32 }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn room(_: &ObjectId) -> u32 {
        0
    }

    /// Writes the fuel left to `at`. The metering pass puts the write in place of the call.
    ///
    /// # Safety
    /// `at` is 8-aligned and good for writing 8 bytes.
    #[inline(always)]
    pub unsafe fn mark(at: *mut i64) {
        #[cfg(target_arch = "wasm32")]
        // SAFETY: a host function with this exact signature, which writes 8 bytes at `at`.
        unsafe {
            pe_mark(at)
        };
        #[cfg(not(target_arch = "wasm32"))]
        let _ = at;
    }

    #[cfg(target_arch = "wasm32")]
    pub fn elapsed() -> f32 {
        // SAFETY: a host function with this exact signature.
        unsafe { pe_elapsed() }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn elapsed() -> f32 {
        0.0
    }

    #[cfg(target_arch = "wasm32")]
    fn read_with<C: Component>(read: impl FnOnce(*mut u8, usize) -> i32) -> Option<C> {
        let mut storage = core::mem::MaybeUninit::<C>::uninit();
        let len = core::mem::size_of::<C>();
        // SAFETY: the host is given the exact capacity and only writes to this row. Decode fields
        // from bytes so even a mismatched component descriptor cannot create an invalid Rust value.
        unsafe {
            let ptr = storage.as_mut_ptr().cast::<u8>();
            ptr.write_bytes(0, len);
            let rc = read(ptr, len);
            (rc == 1).then(|| C::decode_row(core::slice::from_raw_parts(ptr, len))).flatten()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn get<C: Component>(_: u32, _: ObjectId, _: &ObjectId) -> Option<C> {
        None
    }

    #[cfg(target_arch = "wasm32")]
    pub fn near(component: u32, centre: ObjectId, radius: f32, how: Search, out: &mut [Near]) -> usize {
        let cap = out.len().min(crate::layout::MAX_NEAR);
        let flags = if how.include_disabled { crate::layout::near::INCLUDE_DISABLED } else { 0 };
        // SAFETY: the host checks the capacity and writes at most that many plain-data Near records.
        unsafe { pe_query_near(component, &centre, radius, flags, out.as_mut_ptr(), cap) as usize }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn near(_: u32, _: ObjectId, _: f32, _: Search, _: &mut [Near]) -> usize {
        0
    }

    #[cfg(target_arch = "wasm32")]
    #[link(wasm_import_module = "pe")]
    unsafe extern "C" {
        #[link_name = "get_for"]
        fn pe_get(component: u32, object: *const ObjectId, dst: *mut u8, cap: usize, by: *const ObjectId) -> i32;
        #[link_name = "get_published"]
        fn pe_get_published(component: u32, object: *const ObjectId, dst: *mut u8, cap: usize) -> i32;
        #[link_name = "local_user"]
        fn pe_local_user(dst: *mut u8);
        #[link_name = "elapsed"]
        fn pe_elapsed() -> f32;
        #[link_name = "for_set"]
        fn pe_for_set(slot: u32, by: *const ObjectId, object: *const ObjectId, dst: *mut u8, len: usize) -> i32;
        #[link_name = "is_on_for"]
        fn pe_is_on(object: *const ObjectId, component: i32, by: *const ObjectId) -> i32;
        #[link_name = "mark"]
        fn pe_mark(at: *mut i64);
        #[link_name = "room"]
        fn pe_room(me: *const ObjectId) -> i32;
        #[link_name = "member"]
        fn pe_member(list: u32, index: u32, dst: *mut u8) -> i32;
        #[link_name = "call"]
        fn pe_call(
            slot: u32,
            object: *const ObjectId,
            args: *const u8,
            args_len: usize,
            results: *mut u8,
            results_len: usize,
            by: *const ObjectId,
        ) -> i32;
        #[link_name = "tell"]
        fn pe_tell(slot: u32, object: *const ObjectId, args: *const u8, args_len: usize, by: *const ObjectId);
        #[link_name = "query_near_with"]
        fn pe_query_near(
            component: u32,
            centre: *const ObjectId,
            radius: f32,
            flags: u32,
            dst: *mut Near,
            cap: usize,
        ) -> i32;
        #[link_name = "rand"]
        fn pe_rand(object: i32, stream: i32) -> i64;
    }

    /// 64 bits for (frame, system, `object`, `stream`); the host keys the stream, the guest only names the object.
    #[cfg(target_arch = "wasm32")]
    pub fn rand(object: &[u8; 16], stream: u32) -> u64 {
        // SAFETY: a host function of ABI v0 with this exact signature; it reads the 16 bytes at `object`.
        unsafe { pe_rand(object.as_ptr() as usize as i32, stream as i32) as u64 }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn rand(object: &[u8; 16], stream: u32) -> u64 {
        u64::from_le_bytes(object[..8].try_into().unwrap()) ^ stream as u64
    }
}

/// `pe_manifest()`: encode into a static buffer and return its pointer (low 32 bits) and length (high 32).
pub fn manifest(uses: &[manifest::Use], components: &[crate::component::ComponentInfo], systems: &[System]) -> i64 {
    // Nothing it calls is the script's, so its buffer is never borrowed twice; a system still has no use for it.
    if systems.len() > 64 || RUNNING.load(Ordering::Relaxed) {
        return 0;
    }
    let mut list = [SystemInfo::EMPTY; 64];
    for (i, s) in systems.iter().enumerate() {
        list[i] = s.info;
    }
    // SAFETY: wasm32 runs one thread; the manifest buffer is written only here and read by the host after return.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(MANIFEST) };
    let area = core::ptr::addr_of!(AREA) as usize as u32;
    match manifest::encode(
        buf,
        crate::ABI_VERSION as u32,
        (area, BATCH_BYTES as u32),
        uses,
        components,
        &list[..systems.len()],
    ) {
        Some(len) => (buf.as_ptr() as usize as u32 as i64) | ((len as i64) << 32),
        None => 0,
    }
}

/// `pe_run(system, batch)`: run one system over the batch the host wrote into the area. The host calls it; from inside a
/// system it gives [`status::BAD_BATCH`].
pub fn run(systems: &[System], system: i32, _batch: i32) -> i32 {
    let Some(s) = usize::try_from(system).ok().and_then(|i| systems.get(i)) else { return status::NO_SYSTEM };
    if RUNNING.swap(true, Ordering::Relaxed) {
        return status::BAD_BATCH;
    }
    let status = lend(s);
    RUNNING.store(false, Ordering::Relaxed);
    status
}

/// Runs `s` on the area, which nothing else borrows while [`RUNNING`] is set.
fn lend(s: &System) -> i32 {
    // SAFETY: wasm32 runs one thread, the host writes the area only between calls, and `run` lets one borrow in at a
    // time.
    let area: &mut [u8] = unsafe { &mut (&mut *core::ptr::addr_of_mut!(AREA)).0 };
    if s.info.context != Context::Link {
        return (s.run)(BatchArea(area));
    }
    // A pure link gets only its own part of the area, which the host wrote whole. The rest is zero, and a link that wrote
    // there would fault (logic.md 3.7). The header's empty command buffer marks the end.
    let end = BatchHeader::from_bytes(area[..HEADER_BYTES].try_into().expect("the area holds a header")).cmd as usize;
    match area.get_mut(..end) {
        Some(own) => (s.run)(BatchArea(own)),
        None => status::BAD_BATCH,
    }
}

/// The batch area handed to a system's generated runner. Only [`Batch::new`] opens it.
pub struct BatchArea<'a>(&'a mut [u8]);

impl<'a> BatchArea<'a> {
    /// A method's area without its end, and its end: where its values are ([`VALUES_BYTES`]).
    pub fn with_values(self) -> Option<(BatchArea<'a>, ValuesArea<'a>)> {
        let at = self.0.len().checked_sub(VALUES_BYTES)?;
        let (rows, values) = self.0.split_at_mut(at);
        Some((BatchArea(rows), ValuesArea(values)))
    }
}

/// A method's arguments, and room for its results.
pub struct ValuesArea<'a>(&'a mut [u8]);

impl ValuesArea<'_> {
    pub fn args<V: Values>(&self) -> Option<V> {
        V::take(self.0.get(..size_of_values(V::KINDS))?)
    }

    pub fn give<V: Values>(&mut self, results: V) {
        results.put(&mut self.0[MAX_VALUE_BYTES as usize..][..size_of_values(V::KINDS)]);
    }
}

/// Declares a system: its stage, the components it reads and writes on each bound object, and its body, which runs
/// once per bound object with `ctx` ([`Ctx`]) and `me` (a row with a shared reference per read component and a
/// mutable one per written component).
///
/// Field grain (logic.md 3.5, SDK 3): a binding may list the fields it uses, so the order links systems by field,
/// not by component. In `write:`, `mut` marks a written field, a bare field is read, and `prev` reads a field as it
/// was before this step's script writes: `write: [t: Transform { mut position, rotation }]`. Writing a field not
/// marked `mut` faults the script. In `read:`, fields are reads only, and `prev` before the binding reads it as last
/// step's: `read: [prev h: Health { hp }]`. A binding without a list uses its whole component. The row's type is the
/// whole component either way.
///
/// **`when: [Bell { pulls }]`, right after `stage`, makes it wait** (logic.md 3.5b, SDK 5): it runs on an object only when
/// one of those fields has changed there since it last ran, instead of in every step. An object it has never seen counts
/// as seen, so a first value starts nothing. What it writes itself doesn't start it again. The fields are ones of its
/// `read:` or `write:` lists; without braces, any field of the component counts. A value that changes and changes back
/// between two steps is missed, so count events upwards. The rest of what it reads, the time and other objects, starts
/// nothing. It costs nothing on objects where nothing changed, so prefer it wherever a script would otherwise check in every
/// step whether something happened.
///
/// `stage: Frame` makes it a per-frame system, and the whole script a local one (logic.md 7.5): it runs once per
/// display frame on each player's own machine, gets `ctx.elapsed_s()`, and writes only that player's own values, so a
/// written field of the script's own components must be `#[decoupled]` or `#[desynchronized]`.
///
/// The optional reads list declares cross-object reads (`reads: [Door, prev Health]`). Place it after `write`.
/// Then `sets: [Door { mut angle, locked }]` lists what it sets on other objects ([`Ctx::set`](crate::guest::Ctx::set)):
/// `mut` marks a field it sets, and a bare one is only read. Optional, in this order after them: `creates: true` lets the body create, destroy and copy objects; `physics:
/// true` lets it set velocities and place players; `emits: ["name", ...]` lists the event types it may emit (once for
/// the world), which `ctx.emit` names by index; `members: true` lets it read who is in the session (`ctx.members()`,
/// `ctx.joined()`, `ctx.left()`); `draws: true` lets a per-frame system place its objects in the picture (`ctx.draw`);
/// `calls: [door::open]` lists the other scripts' methods it may call (`ctx.call`, `ctx.tell`, [`methods_of!`](crate::methods_of!)).
///
/// ```ignore
/// pe_sdk::system! {
///     fn pulse(stage: PrePhysics, read: [blink: Blink], write: [light: Light { mut intensity }]) |ctx, me| {
///         me.light.intensity = if (ctx.time_s() / me.blink.period).fract() < 0.5 { 1.0 } else { 0.0 };
///     }
/// }
/// ```
#[macro_export]
macro_rules! system {
    ($(#[$m:meta])* fn $name:ident (stage: $stage:ident, $(when: [$($wt:ty $({ $($wf:ident),+ $(,)? })?),+ $(,)?],)? read: [$($r:tt)*], write: [$($w:tt)*] $(, reads: [$($o:tt)*])? $(, sets: [$($st:ty { $($sf:tt)* }),+ $(,)?])? $(, creates: $creates:literal)? $(, physics: $physics:literal)? $(, emits: [$($ev:literal),* $(,)?])? $(, members: $members:literal)? $(, draws: $draws:literal)? $(, calls: [$($call:ty),* $(,)?])?) |$ctx:ident, $me:ident| $body:block) => {
        $crate::__pe_system! {
            @read [] [$($r)*]
            @write [] [$($w)*]
            @other [] [$($($o)*)?]
            @rest { $(#[$m])* fn $name ($stage) when [$($(($wt [$($($wf)+)?]))+)?] sets [$($(($st [$($sf)*]))+)?] creates [$($creates)?] physics [$($physics)?] emits [$($($ev),*)?] members [$($members)?] draws [$($draws)?] calls [$($($call),*)?] |$ctx, $me| $body }
        }
    };
}

/// Declares a pure link (logic.md 3.7, SDK 4): a function from fields of an object to other fields of it, which the
/// engine keeps equal to the function. It runs only where an input changed, so it is the standard way to drive a value
/// from others.
///
/// The lists are [`system!`](crate::system)'s: in `read:` and `write:`, a plain field is an input, and `mut` marks an
/// output. The body gets `me` and no `ctx`: a link has no time, random numbers, queries, commands or events. An input it
/// doesn't list reads as 0, and so does an output before the body sets it. An output is the link's own: anything else
/// written to it is put back in the same step. So a link that writes its object's `Transform` can't read its `Pose`,
/// which is composed from it. A link that keeps anything between runs (a `static`) faults.
///
/// `through:` reads another object's row, the one a field of the link's own row names: `b.target -> h: Health { hp }`
/// is `me.h`, an `Option`, `None` when `target` names nothing or an object without `Health`. The link must list `target`
/// among its inputs.
///
/// ```ignore
/// pe_sdk::link! {
///     fn glow(read: [s: Switch { on }, d: Dial { level }], write: [l: Light { mut intensity }]) |me| {
///         me.l.intensity = if me.s.on != 0 { me.d.level } else { 0.0 };
///     }
/// }
/// pe_sdk::script!(components: [Switch, Dial, Light], systems: [glow]);
/// ```
#[macro_export]
macro_rules! link {
    ($(#[$m:meta])* fn $name:ident (read: [$($r:tt)*], $(through: [$($t:tt)*],)? write: [$($w:tt)*] $(,)?) |$me:ident| $body:block) => {
        $crate::__pe_system! {
            @read [] [$($r)*]
            @write [] [$($w)*]
            @other [] [$($($t)*)?]
            @link { $(#[$m])* fn $name |$me| $body }
        }
    };
}

/// Declares a method (logic.md 3.8, SDK 4): a function other scripts call on an object that runs this script. It reads
/// and writes that object's components with this script's own rights, whoever calls it.
///
/// The arguments and the result are component field types, at most 64 bytes each way. The lists are
/// [`system!`](crate::system)'s, and `reads: [...]`, `sets: [...]`, `creates: true`, `physics: true`, `emits: [...]`, `members: true` and
/// `calls: [...]` may follow `write:` in that order. List the method among `script!`'s `systems`.
///
/// The objects it creates, the ones it destroys and the bodies it moves are this script's, as for its own systems, and
/// its caller needs no such rights. All of it happens after the caller has run, in the order of the calls. A command that
/// doesn't fit is an error to handle (`ctx.create(&row).unwrap()` stops this script).
///
/// The body runs in the caller's place in the step: it has no stage and no `prev`. **The arguments come from another
/// script, so check them:** a panic here stops this script for everyone, not the caller. One that runs too long stops the
/// caller instead. `ctx.rand` gives the same numbers in every call on one object in one step.
///
/// ```ignore
/// pe_sdk::method! {
///     /// Pushes the door by `force`; false if it is locked.
///     fn open(force: f32) -> bool, read: [l: Lock { shut }], write: [d: Door { mut angle }] |ctx, me| {
///         if !me.l.shut {
///             me.d.angle += force.clamp(0.0, 1.0);
///         }
///         !me.l.shut
///     }
/// }
/// pe_sdk::script!(components: [Lock, Door], systems: [swing, open]);
/// ```
#[macro_export]
macro_rules! method {
    ($(#[$m:meta])* fn $name:ident ($($a:ident : $at:ty),* $(,)?) $(-> $r:ty)?, read: [$($rd:tt)*], write: [$($w:tt)*] $(, reads: [$($o:tt)*])? $(, sets: [$($st:ty { $($sf:tt)* }),+ $(,)?])? $(, creates: $creates:literal)? $(, physics: $physics:literal)? $(, emits: [$($ev:literal),* $(,)?])? $(, members: $members:literal)? $(, calls: [$($call:ty),* $(,)?])? |$ctx:ident, $me:ident| $body:block) => {
        $crate::__pe_system! {
            @read [] [$($rd)*]
            @write [] [$($w)*]
            @other [] [$($($o)*)?]
            @method { $(#[$m])* fn $name [$(($a : $at))*] [$($r)?] sets [$($(($st [$($sf)*]))+)?] creates [$($creates)?] physics [$($physics)?] emits [$($($ev),*)?] members [$($members)?] calls [$($($call),*)?] |$ctx, $me| $body }
        }
    };
}

/// Declares another script's methods, as that script gives them, for `calls:` and `ctx.call` (logic.md 3.8). `script!`'s
/// `uses` says which script the name is.
///
/// ```ignore
/// pe_sdk::methods_of! { door { fn open(force: f32) -> bool; } }
/// pe_sdk::system! {
///     fn press(stage: PrePhysics, read: [b: Button { door }], write: [p: Pressed], calls: [door::open]) |ctx, me| {
///         me.p.worked = ctx.call(door::open, me.b.door, (0.5,)) == Ok(true);
///     }
/// }
/// pe_sdk::script!(uses: [door = "9f2c…"], components: [Button, Pressed], systems: [press]);
/// ```
#[macro_export]
macro_rules! methods_of {
    ($($alias:ident { $($(#[$m:meta])* fn $name:ident ($($a:ident : $at:ty),* $(,)?) $(-> $r:ty)?;)* })*) => {$(
        #[allow(non_snake_case)]
        pub mod $alias {
            #[allow(unused_imports)]
            use super::*;
            $(
                $(#[$m])*
                #[allow(non_camel_case_types)]
                #[derive(Clone, Copy, Debug)]
                pub struct $name;

                impl $crate::guest::Method for $name {
                    const ALIAS: &'static str = stringify!($alias);
                    const NAME: &'static str = stringify!($name);
                    type Args = ($($at,)*);
                    type Results = ($($r,)?);
                    type Out = $crate::__pe_out!($($r)?);
                    fn out(r: Self::Results) -> Self::Out {
                        $crate::__pe_out!(@one r $($r)?)
                    }
                }
            )*
        }
    )*};
}

/// A method's result: nothing or one value, and its tuple.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_out {
    (@one $r:ident) => {{
        let () = $r;
    }};
    (@one $r:ident $t:ty) => {
        $r.0
    };
    (@tuple $v:ident) => {
        $v
    };
    (@tuple $v:ident $t:ty) => {
        ($v,)
    };
    () => {
        ()
    };
    ($t:ty) => {
        $t
    };
}

/// `system!`'s and `link!`'s steps: the binding lists are brought to one form, then the module is written.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_system {
    // `read:` entries, to `(prev|now name: Type [fields])`.
    (@read [$($d:tt)*] [prev $n:ident : $t:ty { $($f:tt)* } $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($d)* (prev $n : $t [$($f)*])] [$($($x)*)?] $($rest)* }
    };
    (@read [$($d:tt)*] [prev $n:ident : $t:ty $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($d)* (prev $n : $t [*])] [$($($x)*)?] $($rest)* }
    };
    (@read [$($d:tt)*] [$n:ident : $t:ty { $($f:tt)* } $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($d)* (now $n : $t [$($f)*])] [$($($x)*)?] $($rest)* }
    };
    (@read [$($d:tt)*] [$n:ident : $t:ty $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($d)* (now $n : $t [*])] [$($($x)*)?] $($rest)* }
    };
    // `write:` entries, to `(name: Type [fields])`.
    (@read [$($rd:tt)*] [] @write [$($d:tt)*] [$n:ident : $t:ty { $($f:tt)* } $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($rd)*] [] @write [$($d)* ($n : $t [$($f)*])] [$($($x)*)?] $($rest)* }
    };
    (@read [$($rd:tt)*] [] @write [$($d:tt)*] [$n:ident : $t:ty $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($rd)*] [] @write [$($d)* ($n : $t [*])] [$($($x)*)?] $($rest)* }
    };
    // `through:` entries, to `(binding field name: Type [fields])`.
    (@read [$($rd:tt)*] [] @write [$($wd:tt)*] [] @other [$($d:tt)*] [$b:ident . $g:ident -> $n:ident : $t:ty { $($f:tt)* } $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($rd)*] [] @write [$($wd)*] [] @other [$($d)* ($b $g $n : $t [$($f)*])] [$($($x)*)?] $($rest)* }
    };
    (@read [$($rd:tt)*] [] @write [$($wd:tt)*] [] @other [$($d:tt)*] [$b:ident . $g:ident -> $n:ident : $t:ty $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($rd)*] [] @write [$($wd)*] [] @other [$($d)* ($b $g $n : $t [*])] [$($($x)*)?] $($rest)* }
    };
    // `reads:` entries, to `(prev|now Type)`.
    (@read [$($rd:tt)*] [] @write [$($wd:tt)*] [] @other [$($d:tt)*] [prev $t:ty $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($rd)*] [] @write [$($wd)*] [] @other [$($d)* (prev $t)] [$($($x)*)?] $($rest)* }
    };
    (@read [$($rd:tt)*] [] @write [$($wd:tt)*] [] @other [$($d:tt)*] [$t:ty $(, $($x:tt)*)?] $($rest:tt)*) => {
        $crate::__pe_system! { @read [$($rd)*] [] @write [$($wd)*] [] @other [$($d)* (now $t)] [$($($x)*)?] $($rest)* }
    };
    // Every list is in one form: write a link's module.
    (@read [$(($rp:ident $rn:ident : $rt:ty [$($rf:tt)*]))*] []
     @write [$(($wn:ident : $wt:ty [$($wf:tt)*]))*] []
     @other [$(($tb:ident $tg:ident $tn:ident : $tt:ty [$($tf:tt)*]))*] []
     @link { $(#[$m:meta])* fn $name:ident |$me:ident| $body:block }) => {
        $(#[$m])*
        #[allow(non_snake_case)]
        pub mod $name {
            #[allow(unused_imports)]
            use super::*;
            use $crate::component::Component as _;

            /// The object's components, as the link is shown them.
            pub struct Row<'r> {
                $(pub $rn: &'r $rt,)*
                $(pub $wn: &'r mut $wt,)*
                $(pub $tn: Option<&'r $tt>,)*
            }

            /// The object's own bindings, by name, with their fields: what a reference is looked up in.
            #[allow(dead_code)]
            const OWN: &[(&str, &[$crate::component::FieldDesc])] = &[
                $((stringify!($rn), <$rt as $crate::component::Component>::FIELDS),)*
                $((stringify!($wn), <$wt as $crate::component::Component>::FIELDS),)*
            ];

            pub const SYSTEM: $crate::__pe_own::System = $crate::__pe_own::System {
                info: $crate::manifest::SystemInfo {
                    name: stringify!($name),
                    context: $crate::layout::Context::Link,
                    bound: &[
                        $((<$rt as $crate::component::Component>::NAME, $crate::layout::Access::Read),)*
                        $((<$wt as $crate::component::Component>::NAME, $crate::layout::Access::Write),)*
                        $((<$tt as $crate::component::Component>::NAME, $crate::layout::Access::Read),)*
                    ],
                    grain: &[
                        $($crate::__pe_grain!(@read $rp $rt; $($rf)*),)*
                        $($crate::__pe_grain!(@write $wt; [] [] []; $($wf)*),)*
                        $($crate::__pe_grain!(@read now $tt; $($tf)*),)*
                    ],
                    through: &[
                        $($crate::__pe_grain!(@own $rn),)*
                        $($crate::__pe_grain!(@own $wn),)*
                        $(Some($crate::manifest::reference(OWN, stringify!($tb), stringify!($tg))),)*
                    ],
                    ..$crate::manifest::SystemInfo::EMPTY
                },
                run,
            };

            // `k` counts the references, of which there may be none.
            #[allow(unused_assignments, unused_mut, unused_variables)]
            fn run(area: $crate::__pe_own::BatchArea<'_>) -> i32 {
                let info = &SYSTEM.info;
                let sizes: &[u32] = &[
                    $(<$rt as $crate::component::Component>::SIZE,)*
                    $(<$wt as $crate::component::Component>::SIZE,)*
                    $(<$tt as $crate::component::Component>::SIZE,)*
                ];
                let mut batch = match $crate::__pe_own::Batch::new(area, info, sizes) {
                    Ok(b) => b,
                    Err(s) => return s,
                };
                $(let $rn: &[$rt] = match batch.read::<$rt>() { Ok(c) => c, Err(s) => return s };)*
                $(let $wn: &mut [$wt] = match batch.write::<$wt>() { Ok(c) => c, Err(s) => return s };)*
                let mut k = OWN.len();
                $(
                    let $tn: Option<&$tt> = match batch.followed::<$tt>(k) { Ok(c) => c, Err(s) => return s };
                    k += 1;
                )*
                let body = |$me: Row<'_>| $body;
                for i in 0..batch.n() {
                    body(Row { $($rn: &$rn[i],)* $($wn: &mut $wn[i],)* $($tn,)* });
                }
                $crate::layout::status::OK
            }
        }
    };
    // The same for a method's.
    (@read [$(($rp:ident $rn:ident : $rt:ty [$($rf:tt)*]))*] []
     @write [$(($wn:ident : $wt:ty [$($wf:tt)*]))*] []
     @other [$(($op:ident $ot:ty))*] []
     @method { $(#[$m:meta])* fn $name:ident [$(($a:ident : $at:ty))*] [$($r:ty)?] sets [$(($st:ty [$($sf:tt)*]))*] creates [$($creates:literal)?] physics [$($physics:literal)?] emits [$($ev:literal),*] members [$($members:literal)?] calls [$($call:ty),*] |$ctx:ident, $me:ident| $body:block }) => {
        $(#[$m])*
        #[allow(non_snake_case)]
        pub mod $name {
            #[allow(unused_imports)]
            use super::*;
            use $crate::component::Component as _;

            /// The object's components.
            pub struct Row<'r> {
                $(pub $rn: &'r $rt,)*
                $(pub $wn: &'r mut $wt,)*
                #[doc(hidden)]
                pub __row: ::core::marker::PhantomData<&'r ()>,
            }

            type Args = ($($at,)*);
            type Results = ($($r,)?);

            pub const SYSTEM: $crate::__pe_own::System = $crate::__pe_own::System {
                info: $crate::manifest::SystemInfo {
                    name: stringify!($name),
                    context: $crate::layout::Context::Method,
                    bound: &[
                        $((<$rt as $crate::component::Component>::NAME, $crate::layout::Access::Read),)*
                        $((<$wt as $crate::component::Component>::NAME, $crate::layout::Access::Write),)*
                    ],
                    grain: &[
                        $($crate::__pe_grain!(@read $rp $rt; $($rf)*),)*
                        $($crate::__pe_grain!(@write $wt; [] [] []; $($wf)*),)*
                    ],
                    reads_other: &[$(<$ot as $crate::component::Component>::NAME,)*],
                    prev_other: &[$($crate::__pe_grain!(@prev $op),)*],
                    emits: &[$(($ev, false),)*],
                    // `|`, not `||`: after a branch the lists below would be no constants any more, and `creates` with `sets` would not build.
                    creates: false $(| $creates)?,
                    physics: false $(| $physics)?,
                    members: false $(| $members)?,
                    calls: &[$(<$call as $crate::guest::Method>::CALL),*],
                    sets: &[$((<$st as $crate::component::Component>::NAME, $crate::__pe_grain!(@write $st; [] [] []; $($sf)*))),*],
                    args: $crate::__pe_own::fitting(<Args as $crate::guest::Values>::KINDS),
                    results: $crate::__pe_own::fitting(<Results as $crate::guest::Values>::KINDS),
                    ..$crate::manifest::SystemInfo::EMPTY
                },
                run,
            };

            fn run(area: $crate::__pe_own::BatchArea<'_>) -> i32 {
                const BAD: i32 = $crate::layout::status::BAD_BATCH;
                let sizes: &[u32] = &[
                    $(<$rt as $crate::component::Component>::SIZE,)*
                    $(<$wt as $crate::component::Component>::SIZE,)*
                ];
                let Some((area, mut values)) = area.with_values() else { return BAD };
                let Some(args) = values.args::<Args>() else { return BAD };
                let mut batch = match $crate::__pe_own::Batch::new(area, &SYSTEM.info, sizes) {
                    Ok(b) => b,
                    Err(s) => return s,
                };
                if batch.n() != 1 {
                    return BAD;
                }
                $(let $rn: &[$rt] = match batch.read::<$rt>() { Ok(c) => c, Err(s) => return s };)*
                $(let $wn: &mut [$wt] = match batch.write::<$wt>() { Ok(c) => c, Err(s) => return s };)*
                let row = Row {
                    $($rn: &$rn[0],)*
                    $($wn: &mut $wn[0],)*
                    __row: ::core::marker::PhantomData,
                };
                let body = |$ctx: &mut $crate::guest::Ctx<'_, '_>, $me: Row<'_>, ($($a,)*): Args| -> $crate::__pe_out!($($r)?) { $body };
                let out = body(&mut batch.ctx(0), row, args);
                values.give::<Results>($crate::__pe_out!(@tuple out $($r)?));
                batch.finish()
            }
        }
    };
    // The same for a step system's.
    (@read [$(($rp:ident $rn:ident : $rt:ty [$($rf:tt)*]))*] []
     @write [$(($wn:ident : $wt:ty [$($wf:tt)*]))*] []
     @other [$(($op:ident $ot:ty))*] []
     @rest { $(#[$m:meta])* fn $name:ident ($stage:ident) when [$(($ht:ty [$($hf:ident)*]))*] sets [$(($st:ty [$($sf:tt)*]))*] creates [$($creates:literal)?] physics [$($physics:literal)?] emits [$($ev:literal),*] members [$($members:literal)?] draws [$($draws:literal)?] calls [$($call:ty),*] |$ctx:ident, $me:ident| $body:block }) => {
        $(#[$m])*
        #[allow(non_snake_case)]
        pub mod $name {
            #[allow(unused_imports)]
            use super::*;
            use $crate::component::Component as _;

            /// One bound object's components.
            pub struct Row<'r> {
                $(pub $rn: &'r $rt,)*
                $(pub $wn: &'r mut $wt,)*
            }

            pub const SYSTEM: $crate::__pe_own::System = $crate::__pe_own::System {
                info: $crate::manifest::SystemInfo {
                    name: stringify!($name),
                    stage: $crate::__pe_stage!(@stage $stage),
                    context: $crate::__pe_stage!(@context $stage),
                    bound: &[
                        $((<$rt as $crate::component::Component>::NAME, $crate::layout::Access::Read),)*
                        $((<$wt as $crate::component::Component>::NAME, $crate::layout::Access::Write),)*
                    ],
                    grain: &[
                        $($crate::__pe_grain!(@read $rp $rt; $($rf)*),)*
                        $($crate::__pe_grain!(@write $wt; [] [] []; $($wf)*),)*
                    ],
                    reads_other: &[$(<$ot as $crate::component::Component>::NAME,)*],
                    prev_other: &[$($crate::__pe_grain!(@prev $op),)*],
                    emits: &[$(($ev, false),)*],
                    creates: false $(| $creates)?,
                    physics: false $(| $physics)?,
                    members: false $(| $members)?,
                    draws: false $(| $draws)?,
                    calls: &[$(<$call as $crate::guest::Method>::CALL),*],
                    sets: &[$((<$st as $crate::component::Component>::NAME, $crate::__pe_grain!(@write $st; [] [] []; $($sf)*))),*],
                    when: &[$((<$ht as $crate::component::Component>::NAME, $crate::__pe_grain!(@when $ht; $($hf)*))),*],
                    ..$crate::manifest::SystemInfo::EMPTY
                },
                run,
            };

            // A per-frame system writes only fields that are each player's own, where the script's own components say.
            const _: () = assert!(
                true $(&& {
                    // A const of its own: a field list borrows for `'static`, which an argument's temporaries don't.
                    const GRAIN: $crate::manifest::Grain = $crate::__pe_grain!(@write $wt; [] [] []; $($wf)*);
                    $crate::manifest::may_write_in(
                        $crate::__pe_stage!(@context $stage),
                        <$wt as $crate::component::Component>::NAME,
                        <$wt as $crate::component::Component>::FIELDS,
                        &GRAIN,
                    )
                })*,
                "a per-frame system may write only #[decoupled] and #[desynchronized] fields"
            );

            const SIZES: &[u32] = &[
                $(<$rt as $crate::component::Component>::SIZE,)*
                $(<$wt as $crate::component::Component>::SIZE,)*
            ];

            fn run(area: $crate::__pe_own::BatchArea<'_>) -> i32 {
                let info = &SYSTEM.info;
                let mut batch = match $crate::__pe_own::Batch::new(area, info, SIZES) {
                    Ok(b) => b,
                    Err(s) => return s,
                };
                $(let $rn: &[$rt] = match batch.read::<$rt>() { Ok(c) => c, Err(s) => return s };)*
                $(let $wn: &mut [$wt] = match batch.write::<$wt>() { Ok(c) => c, Err(s) => return s };)*
                fn __pe_body($ctx: &mut $crate::guest::Ctx<'_, '_>, $me: Row<'_>) -> Result<(), $crate::guest::Full> {
                    $body
                    #[allow(unreachable_code)]
                    Ok(())
                }
                // Their names are ones no script may have: whatever is declared here hides what the script declares outside.
                #[allow(non_camel_case_types)]
                struct __pe_copies {
                    $($rn: $rt,)*
                    $($wn: $wt,)*
                }
                // All that is counted for a row (4.5), from its first mark to its second. Never inlined: in the loop below the
                // compiler could make other code for the first row than for the rest, and what a row costs would depend on which
                // others are there.
                #[inline(never)]
                fn __pe_one(batch: &mut $crate::__pe_own::Batch<'_>, i: usize, copy: &mut __pe_copies) -> i32 {
                    let before = batch.begin(i);
                    let ran = __pe_body(&mut batch.ctx(i), Row { $($rn: &copy.$rn,)* $($wn: &mut copy.$wn,)* });
                    if batch.again(before) {
                        return $crate::layout::status::AGAIN;
                    }
                    if ran.is_err() || batch.untold() {
                        return $crate::layout::status::COMMANDS_FULL;
                    }
                    batch.end(i);
                    $crate::layout::status::OK
                }
                let mut status = $crate::layout::status::OK;
                for i in 0..batch.n() {
                    // In one place for every row, so that its address says nothing of what is beside it (4.1b).
                    let mut copy = __pe_copies { $($rn: $rn[i],)* $($wn: $wn[i],)* };
                    status = __pe_one(&mut batch, i, &mut copy);
                    if status != $crate::layout::status::OK {
                        break;
                    }
                    $($wn[i] = copy.$wn;)*
                }
                let done = batch.finish();
                if status == $crate::layout::status::OK { done } else { status }
            }
        }
    };
}

/// `stage:` in `system!`: a step system's stage, or `Frame` for a per-frame system, which has none (logic.md 7.5).
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_stage {
    (@stage Frame) => {
        $crate::layout::Stage::PrePhysics
    };
    (@stage $s:ident) => {
        $crate::layout::Stage::$s
    };
    (@context Frame) => {
        $crate::layout::Context::Frame
    };
    (@context $s:ident) => {
        $crate::layout::Context::Step
    };
}

/// A binding's [`Grain`](crate::manifest::Grain), from its field list.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_grain {
    // A link's binding on its own object, in its `through` list.
    (@own $n:ident) => { None };
    (@prev prev) => { true };
    (@prev now) => { false };
    // `when:`: no list is the whole component.
    (@when $t:ty;) => {
        $crate::manifest::Fields::All
    };
    (@when $t:ty; $($f:ident)+) => {
        $crate::manifest::Fields::List(&$crate::manifest::sorted([
            $($crate::manifest::field(<$t as $crate::component::Component>::FIELDS, stringify!($f))),+
        ]))
    };
    // `read:`: no list (`*` here) is the whole component; a list is reads only; empty braces don't build.
    (@read $p:ident $t:ty; *) => {
        $crate::manifest::Grain::read($crate::__pe_grain!(@prev $p), $crate::manifest::Fields::All)
    };
    (@read $p:ident $t:ty;) => {
        compile_error!("an empty field list reads nothing; leave the braces out to read the whole component")
    };
    (@read $p:ident $t:ty; $($f:ident),+ $(,)?) => {
        $crate::manifest::Grain::read(
            $crate::__pe_grain!(@prev $p),
            $crate::manifest::Fields::List(&$crate::manifest::sorted([
                $($crate::manifest::field(<$t as $crate::component::Component>::FIELDS, stringify!($f))),+
            ])),
        )
    };
    (@read $p:ident $t:ty; $($x:tt)*) => {
        compile_error!("a `read:` binding lists plain field names; `mut` and `prev` on a field are for `write:`")
    };
    // `write:`: no list (`*` here) writes the whole component; otherwise `mut f` writes, `prev f` reads last step's,
    // `f` reads; empty braces don't build.
    (@write $t:ty; [] [] []; *) => {
        $crate::manifest::Grain::whole($crate::layout::Access::Write)
    };
    (@write $t:ty; [] [] [];) => {
        compile_error!("an empty field list writes nothing; leave the braces out to write the whole component")
    };
    (@write $t:ty; [$($r:ident)*] [$($w:ident)*] [$($p:ident)*]; mut $f:ident $(, $($x:tt)*)?) => {
        $crate::__pe_grain!(@write $t; [$($r)*] [$($w)* $f] [$($p)*]; $($($x)*)?)
    };
    (@write $t:ty; [$($r:ident)*] [$($w:ident)*] [$($p:ident)*]; prev $f:ident $(, $($x:tt)*)?) => {
        $crate::__pe_grain!(@write $t; [$($r)*] [$($w)*] [$($p)* $f]; $($($x)*)?)
    };
    (@write $t:ty; [$($r:ident)*] [$($w:ident)*] [$($p:ident)*]; $f:ident $(, $($x:tt)*)?) => {
        $crate::__pe_grain!(@write $t; [$($r)* $f] [$($w)*] [$($p)*]; $($($x)*)?)
    };
    (@write $t:ty; [$($r:ident)*] [$($w:ident)*] [$($p:ident)*];) => {
        $crate::manifest::Grain::write(
            &$crate::manifest::sorted([$($crate::manifest::field(<$t as $crate::component::Component>::FIELDS, stringify!($r))),*]),
            &$crate::manifest::sorted([$($crate::manifest::field(<$t as $crate::component::Component>::FIELDS, stringify!($w))),*]),
            &$crate::manifest::sorted([$($crate::manifest::field(<$t as $crate::component::Component>::FIELDS, stringify!($p))),*]),
        )
    };
}

/// The script's exports: `pe_abi_version`, `pe_manifest` and `pe_run` over the listed components and systems.
///
/// `systems` lists its links and methods too. List every component a system uses, the engine's too (logic.md 3.2): a
/// system that writes `Light` needs `components: [Blink, Light]`, not `[Blink]`. A module that leaves one out builds but never binds, so it would never
/// run; the author's check (`code_check`, and the commit) refuses it and names the fix (M1 redo F5).
///
/// ```ignore
/// pe_sdk::script!(components: [Blink, Light], systems: [blink]);
/// ```
///
/// A script that uses another's components (logic.md 7.5) names that script first, by its asset id, which every version
/// of it keeps:
///
/// ```ignore
/// pe_sdk::component! { pub struct dial.Dial { angle: f32 } }
/// pe_sdk::script!(
///     uses: [dial = "9f2c…"], // 64 hex digits
///     components: [Dial, Light],
///     systems: [show],
/// );
/// ```
#[macro_export]
macro_rules! script {
    (components: $c:tt, systems: $s:tt $(,)?) => {
        $crate::script!(uses: [], components: $c, systems: $s);
    };
    (
        uses: [$($alias:ident = $asset:literal),* $(,)?],
        components: [$($c:ty),* $(,)?],
        systems: [$($s:ident),* $(,)?] $(,)?
    ) => {
        const __PE_USES: &[$crate::manifest::Use] =
            &[$($crate::manifest::Use { alias: stringify!($alias), asset: $crate::manifest::asset_id($asset) }),*];
        const __PE_SYSTEMS: &[$crate::__pe_own::System] = &[$($s::SYSTEM),*];

        #[unsafe(no_mangle)]
        pub extern "C" fn pe_abi_version() -> i32 {
            $crate::ABI_VERSION
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn pe_manifest() -> i64 {
            $crate::__pe_own::manifest(__PE_USES, &[$($crate::component::info::<$c>()),*], __PE_SYSTEMS)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn pe_run(system: i32, batch: i32) -> i32 {
            $crate::__pe_own::run(__PE_SYSTEMS, system, batch)
        }
    };
}
