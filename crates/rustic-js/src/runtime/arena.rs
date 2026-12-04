//! Typed arenas indexed by `u32` (ADR 0015), and the write barrier
//! (ADR 0116).
//!
//! A cell can only be changed through [`Arena::get_mut`], so every store
//! into the heap, from the interpreter, a built-in or a host binding,
//! passes the barrier without its caller knowing about generations or
//! marking. The barrier is coarse: it records the *cell* that changes, not
//! the slot, and the collector rescans the whole cell. That is what makes
//! it complete by construction in safe Rust, where a `&mut Object` handed
//! out cannot be watched field by field.

use super::gc::BitSet;
use super::heap::OutOfMemory;

/// Cells of one type, indexed by `u32`. A freed cell is `None` and its
/// index waits on the free list; the lowest free index is reused first so
/// the arena stays compact and its tail can be returned.
#[derive(Debug)]
pub(crate) struct Arena<T> {
    cells: Vec<Option<T>>,
    /// Free indices, highest first, so `pop` reuses the lowest (after a
    /// full sweep; minor and lazy sweeps push in the order they free).
    free: Vec<u32>,
    live: usize,
    generations: Generations,
}

/// What the write barrier records (ADR 0116).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Track {
    /// Nothing: the reference collector needs no barrier.
    #[default]
    Off,
    /// Generational: new cells of nursery arenas are young, other new
    /// cells are remembered at birth, and a change to an old cell puts it
    /// in the remembered set.
    Generational,
    /// An incremental major cycle is marking: every new or changed cell is
    /// logged, and the collector shades and rescans it.
    Marking,
}

/// Per-arena generation and barrier state: one bit per index each for
/// "young" and "logged", plus lists so that a collection visits only those
/// cells.
#[derive(Clone, Debug, Default)]
struct Generations {
    track: Track,
    /// New cells start young. Arenas whose cells are named from outside
    /// the traced graph or rarely allocated (symbols, compiled code) keep
    /// every cell old.
    nursery: bool,
    young: BitSet,
    young_list: Vec<u32>,
    logged: BitSet,
    log: Vec<u32>,
}

impl<T: Clone> Clone for Arena<T> {
    fn clone(&self) -> Self {
        Self {
            cells: self.cells.clone(),
            free: self.free.clone(),
            live: self.live,
            generations: self.generations.clone(),
        }
    }
}

impl<T> Default for Arena<T> {
    fn default() -> Self {
        Self {
            cells: Vec::new(),
            free: Vec::new(),
            live: 0,
            generations: Generations::default(),
        }
    }
}

impl<T> Arena<T> {
    /// An arena whose new cells start young.
    pub(crate) fn nursery() -> Self {
        let mut arena = Self::default();
        arena.generations.nursery = true;
        arena
    }

    pub(crate) fn alloc(&mut self, value: T) -> Result<u32, OutOfMemory> {
        let index = if let Some(index) = self.free.pop() {
            self.cells[index as usize] = Some(value);
            index
        } else {
            let index = u32::try_from(self.cells.len()).map_err(|_| OutOfMemory)?;
            self.cells.push(Some(value));
            index
        };
        self.live += 1;
        self.on_alloc(index);
        Ok(index)
    }

    /// Allocate past every index ever used, leaving the free list alone,
    /// so a run of such allocations gets consecutive indices.
    pub(crate) fn alloc_at_end(&mut self, value: T) -> Result<u32, OutOfMemory> {
        let index = u32::try_from(self.cells.len()).map_err(|_| OutOfMemory)?;
        self.cells.push(Some(value));
        self.live += 1;
        self.on_alloc(index);
        Ok(index)
    }

    /// The allocation half of the barrier: a new cell is young in a
    /// nursery, remembered at birth elsewhere (its contents may name young
    /// cells), and shaded while a major cycle marks.
    #[inline]
    fn on_alloc(&mut self, index: u32) {
        match self.generations.track {
            Track::Off => {}
            Track::Generational if self.generations.nursery => {
                self.generations.young.insert(index);
                self.generations.young_list.push(index);
            }
            Track::Generational | Track::Marking => self.log(index),
        }
    }

    /// The write barrier: the cell at `index` is about to change.
    #[inline]
    fn barrier(&mut self, index: u32) {
        match self.generations.track {
            Track::Off => {}
            Track::Generational => {
                if !self.generations.young.get(index) {
                    self.log(index);
                }
            }
            Track::Marking => self.log(index),
        }
    }

    #[inline]
    fn log(&mut self, index: u32) {
        if self.generations.logged.insert(index) {
            self.generations.log.push(index);
        }
    }

    /// Record a change to the cell at `index` made behind a shared
    /// reference (a `Cell` inside it).
    pub(crate) fn note_write(&mut self, index: u32) {
        self.barrier(index);
    }

    /// The live cell at `index`. Using a freed index is a bug in the
    /// caller's rooting and panics rather than aliasing another value.
    pub(crate) fn get(&self, index: u32) -> &T {
        self.cells[index as usize]
            .as_ref()
            .expect("use of a collected heap cell")
    }

    /// The cell at `index` if it is live.
    pub(crate) fn try_get(&self, index: u32) -> Option<&T> {
        self.cells.get(index as usize).and_then(Option::as_ref)
    }

    /// The live cell at `index`, mutably, through the write barrier.
    pub(crate) fn get_mut(&mut self, index: u32) -> &mut T {
        self.barrier(index);
        self.get_mut_unlogged(index)
    }

    /// [`Arena::get_mut`] without the barrier: for the collector's own
    /// fix-ups and for changes that add no edge (a flag bit).
    pub(crate) fn get_mut_unlogged(&mut self, index: u32) -> &mut T {
        self.cells[index as usize]
            .as_mut()
            .expect("use of a collected heap cell")
    }

    pub(crate) fn live(&self) -> usize {
        self.live
    }

    /// Indices ever allocated (live or free).
    pub(crate) fn extent(&self) -> usize {
        self.cells.len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.cells
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.as_ref().map(|c| (i as u32, c)))
    }

    /// The free list, for the verifier.
    pub(crate) fn free_list(&self) -> &[u32] {
        &self.free
    }

    // ---- generations ------------------------------------------------

    /// Whether the cell at `index` is in the nursery.
    #[inline]
    pub(crate) fn is_young(&self, index: u32) -> bool {
        self.generations.young.get(index)
    }

    /// Make a young cell old at once (an atom: the atom table and shapes
    /// name it from outside the traced graph).
    pub(crate) fn tenure(&mut self, index: u32) {
        self.generations.young.remove(index);
    }

    /// Young cells (some may have been tenured since).
    pub(crate) fn young_list(&self) -> &[u32] {
        &self.generations.young_list
    }

    /// Take the barrier log (remembered set or shading log), clearing it.
    pub(crate) fn take_log(&mut self) -> Vec<u32> {
        let log = std::mem::take(&mut self.generations.log);
        for &index in &log {
            self.generations.logged.remove(index);
        }
        log
    }

    /// Whether `index` is in the barrier log.
    pub(crate) fn is_logged(&self, index: u32) -> bool {
        self.generations.logged.get(index)
    }

    /// The barrier log, for the verifier.
    pub(crate) fn logged(&self) -> &[u32] {
        &self.generations.log
    }

    /// What the barrier records.
    pub(crate) fn track(&self) -> Track {
        self.generations.track
    }

    /// Forget generations: every cell is old and nothing is remembered.
    pub(crate) fn reset_generations(&mut self) {
        let _ = self.take_log();
        for &index in &self.generations.young_list {
            self.generations.young.remove(index);
        }
        self.generations.young_list.clear();
        if self.generations.young_list.capacity() > 65536 {
            self.generations.young_list.shrink_to(65536);
        }
    }

    /// Set what the barrier records. Leaving generational tracking
    /// forgets generations.
    pub(crate) fn set_track(&mut self, track: Track) {
        if track == Track::Off {
            self.reset_generations();
        }
        self.generations.track = track;
    }

    /// Minor sweep: free every young cell not in `marks`, handing each to
    /// `on_free`; survivors become old (promotion on first survival).
    /// Freed indices are pushed on the free list as they are found.
    pub(crate) fn sweep_young(&mut self, marks: &BitSet, mut on_free: impl FnMut(u32, T)) -> usize {
        let mut freed = 0;
        let mut list = std::mem::take(&mut self.generations.young_list);
        for &index in &list {
            if !self.generations.young.get(index) {
                continue;
            }
            self.generations.young.remove(index);
            if marks.get(index) {
                continue;
            }
            if let Some(value) = self.cells[index as usize].take() {
                on_free(index, value);
                self.free.push(index);
                freed += 1;
            }
        }
        self.live -= freed;
        list.clear();
        if list.capacity() > 65536 {
            list.shrink_to(65536);
        }
        self.generations.young_list = list;
        freed
    }

    // ---- sweeping ---------------------------------------------------

    /// Free every cell not in `marks`, drop the free tail and give its
    /// memory back. Returns the number of cells freed.
    pub(crate) fn sweep(&mut self, marks: &BitSet) -> usize {
        self.sweep_with(marks, |_| {})
    }

    /// [`Arena::sweep`], showing each cell to `on_free` before it goes.
    pub(crate) fn sweep_with(&mut self, marks: &BitSet, mut on_free: impl FnMut(&T)) -> usize {
        let mut freed = 0;
        for (i, cell) in self.cells.iter_mut().enumerate() {
            if !marks.get(i as u32) {
                if let Some(value) = cell.take() {
                    on_free(&value);
                    freed += 1;
                }
            }
        }
        self.live -= freed;
        while matches!(self.cells.last(), Some(None)) {
            self.cells.pop();
        }
        if self.cells.capacity() > 2 * self.cells.len() + 64 {
            self.cells.shrink_to_fit();
        }
        self.free.clear();
        self.free.extend(
            self.cells
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, c)| c.is_none())
                .map(|(i, _)| i as u32),
        );
        self.free.shrink_to_fit();
        freed
    }

    /// Start a lazy sweep and return the extent it covers. The free list
    /// is rebuilt by [`Arena::sweep_range`] as it passes, so nothing is
    /// allocated into a slot the sweep has not reached yet; until then new
    /// cells go past the end.
    pub(crate) fn begin_lazy_sweep(&mut self) -> u32 {
        self.free.clear();
        u32::try_from(self.cells.len()).unwrap_or(u32::MAX)
    }

    /// Sweep indices `from..to` (clamped to the extent): free cells not in
    /// `marks`, put free slots back on the free list, and show live cells
    /// to `on_live` and freed ones to `on_free`.
    pub(crate) fn sweep_range(
        &mut self,
        from: u32,
        to: u32,
        marks: &BitSet,
        mut on_live: impl FnMut(&T),
        mut on_free: impl FnMut(u32, T),
    ) -> usize {
        let to = (to as usize).min(self.cells.len());
        let mut freed = 0;
        for i in (from as usize)..to {
            let index = i as u32;
            let dead = match &self.cells[i] {
                None => {
                    self.free.push(index);
                    continue;
                }
                Some(value) if marks.get(index) => {
                    on_live(value);
                    continue;
                }
                Some(_) => self.cells[i].take(),
            };
            if let Some(value) = dead {
                on_free(index, value);
            }
            self.free.push(index);
            freed += 1;
        }
        self.live -= freed;
        freed
    }

    /// End a lazy sweep: return the free tail.
    pub(crate) fn end_lazy_sweep(&mut self) {
        while matches!(self.cells.last(), Some(None)) {
            self.cells.pop();
        }
        let len = self.cells.len();
        self.free.retain(|&i| (i as usize) < len);
        if self.cells.capacity() > 2 * self.cells.len() + 64 {
            self.cells.shrink_to_fit();
        }
        if self.free.capacity() > 2 * self.free.len() + 64 {
            self.free.shrink_to_fit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_barrier_remembers_old_cells_and_shades_while_marking() {
        let mut arena: Arena<u32> = Arena::nursery();
        let old = arena.alloc(1).unwrap();
        arena.set_track(Track::Generational);
        let young = arena.alloc(2).unwrap();
        assert!(arena.is_young(young) && !arena.is_young(old));
        *arena.get_mut(young) = 3;
        assert!(arena.logged().is_empty(), "young stores need no barrier");
        *arena.get_mut(old) = 4;
        *arena.get_mut(old) = 5;
        assert_eq!(arena.logged(), &[old]);
        assert_eq!(arena.take_log(), vec![old]);
        assert!(!arena.is_logged(old));
        arena.set_track(Track::Marking);
        let fresh = arena.alloc(6).unwrap();
        *arena.get_mut(young) = 7;
        assert_eq!(arena.logged(), &[fresh, young]);
        arena.set_track(Track::Off);
        assert!(arena.logged().is_empty() && arena.young_list().is_empty());
        assert!(!arena.is_young(young));
    }

    #[test]
    fn minor_and_lazy_sweeps_keep_the_free_list_consistent() {
        let mut arena: Arena<u32> = Arena::nursery();
        arena.set_track(Track::Generational);
        let cells: Vec<u32> = (0..8).map(|i| arena.alloc(i).unwrap()).collect();
        let mut marks = BitSet::default();
        marks.insert(cells[1]);
        marks.insert(cells[5]);
        let mut freed = Vec::new();
        assert_eq!(arena.sweep_young(&marks, |i, _| freed.push(i)), 6);
        assert_eq!(arena.live(), 2);
        assert!(!arena.is_young(cells[1]));
        let end = arena.begin_lazy_sweep();
        // An allocation during the lazy sweep goes past the end.
        let late = arena.alloc(9).unwrap();
        assert_eq!(late, end);
        let mut live = 0;
        let mut marks = BitSet::default();
        marks.insert(cells[5]);
        let n = arena.sweep_range(0, end, &marks, |_| live += 1, |_, _| {});
        assert_eq!((n, live), (1, 1));
        arena.end_lazy_sweep();
        assert_eq!(arena.live(), 2);
        let mut free = arena.free_list().to_vec();
        free.sort_unstable();
        assert_eq!(free, vec![0, 1, 2, 3, 4, 6, 7]);
    }
}
