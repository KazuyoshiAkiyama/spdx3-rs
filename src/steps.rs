// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Splits long work into steps, so that a program can do other work between them.

use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use crate::column::{Column, Packer};

/// The work of a step. A number counts as 1, and so do 8 bytes of a string and 1 byte of JSON.
pub const STEP: usize = 1 << 18;

/// Ends a step.
pub async fn pause() {
    let mut is_over = false;
    poll_fn(|_| match std::mem::replace(&mut is_over, true) {
        true => Poll::Ready(()),
        false => Poll::Pending,
    })
    .await;
}

/// Goes on to the next `pause`, or to the end.
pub fn next_step<T>(work: Pin<&mut (impl Future<Output = T> + ?Sized)>) -> Option<T> {
    match work.poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => Some(result),
        Poll::Pending => None,
    }
}

/// Does all steps.
pub fn run<T>(work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    loop {
        if let Some(result) = next_step(work.as_mut()) {
            return result;
        }
    }
}

/// How much work a step does.
pub struct Pace {
    /// The work of a step.
    pub step: usize,
    /// What is left of it in this step.
    left: usize,
}

impl Pace {
    pub fn new(step: usize) -> Pace {
        Pace { step, left: step }
    }

    pub async fn end_step(&mut self) {
        pause().await;
        self.left = self.step;
    }

    /// Calls `each` for the items until the work that it returns ends the step. False then, even after the last item.
    pub fn fill<T>(
        &mut self,
        items: &mut impl Iterator<Item = T>,
        mut each: impl FnMut(T) -> usize,
    ) -> bool {
        let mut rest = self.left;
        for item in items {
            let work = each(item);
            if work >= rest {
                return false;
            }
            rest -= work;
        }
        self.left = rest;
        true
    }

    pub async fn each<T>(
        &mut self,
        mut items: impl Iterator<Item = T>,
        mut each: impl FnMut(T) -> usize,
    ) {
        while !self.fill(&mut items, &mut each) {
            self.end_step().await;
        }
    }

    pub async fn column(&mut self, numbers: impl IntoIterator<Item = u32>) -> Column {
        let mut packer = Packer::new();
        self.each(numbers.into_iter(), |number| {
            packer.push(number);
            1
        })
        .await;
        packer.finish()
    }
}
