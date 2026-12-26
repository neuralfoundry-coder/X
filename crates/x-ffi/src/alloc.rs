//! 모듈별 할당 추적 (07 §5.5). 시스템 할당자를 그대로 쓰고 크기만 센다.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};

use x_core::accounting::note_alloc;

pub struct Counting;

// SAFETY: 모든 호출을 `System`에 그대로 넘긴다. `note_alloc`은 할당하지 않고 원자 덧셈만 한다.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        note_alloc(l.size() as i64);
        // SAFETY: 호출자의 계약을 그대로 넘긴다.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        note_alloc(-(l.size() as i64));
        // SAFETY: 호출자의 계약을 그대로 넘긴다.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        note_alloc(new as i64 - l.size() as i64);
        // SAFETY: 호출자의 계약을 그대로 넘긴다.
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;
