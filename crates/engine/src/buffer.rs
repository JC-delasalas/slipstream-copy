//! Page-aligned buffers, as unbuffered I/O requires, recycled through a pool.
use crossbeam_channel::{bounded, Receiver, Sender};
use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};

pub const ALIGN: usize = 4096;

struct Raw {
    ptr: *mut u8,
    layout: Layout,
}
unsafe impl Send for Raw {}
unsafe impl Sync for Raw {}
impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

/// A pool buffer. Dropping it hands the memory back to the pool.
pub struct Buf {
    raw: Option<Raw>,
    home: Sender<Raw>,
}
impl Buf {
    pub fn ptr(&self) -> *mut u8 {
        self.raw.as_ref().unwrap().ptr
    }
    pub fn capacity(&self) -> usize {
        self.raw.as_ref().unwrap().layout.size()
    }
    pub fn as_slice(&self) -> &[u8] {
        // Memory was zeroed at allocation, so every byte is initialised.
        unsafe { std::slice::from_raw_parts(self.ptr(), self.capacity()) }
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr(), self.capacity()) }
    }
}
impl Drop for Buf {
    fn drop(&mut self) {
        // If the pool is gone, the send fails and the memory is freed with the error.
        let _ = self.home.send(self.raw.take().unwrap());
    }
}

pub struct Pool {
    tx: Sender<Raw>,
    rx: Receiver<Raw>,
    pub count: usize,
    pub chunk: usize,
}
impl Pool {
    pub fn new(count: usize, chunk: usize) -> Self {
        assert!(count > 0 && chunk > 0 && chunk.is_multiple_of(ALIGN));
        let (tx, rx) = bounded(count);
        let layout = Layout::from_size_align(chunk, ALIGN).unwrap();
        for _ in 0..count {
            let ptr = unsafe { alloc_zeroed(layout) };
            if ptr.is_null() {
                handle_alloc_error(layout);
            }
            let _ = tx.send(Raw { ptr, layout });
        }
        Self { tx, rx, count, chunk }
    }
    fn wrap(&self, raw: Raw) -> Buf {
        Buf { raw: Some(raw), home: self.tx.clone() }
    }
    pub fn get(&self) -> Buf {
        self.wrap(self.rx.recv().expect("pool holds a sender"))
    }
    pub fn try_get(&self) -> Option<Buf> {
        self.rx.try_recv().ok().map(|r| self.wrap(r))
    }
    /// Block until every buffer has come home.
    pub fn wait_idle(&self) {
        let all: Vec<Buf> = (0..self.count).map(|_| self.get()).collect();
        drop(all);
    }
}
