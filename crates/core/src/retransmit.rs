// SPDX-FileCopyrightText: Trident IoT, LLC <https://www.tridentiot.com>
// SPDX-License-Identifier: MIT
//! Spotting frames that are retransmissions of an earlier one.
//!
//! ITU-T G.9959 (01/2015) clause 8.1.3.3.7 requires that "the MAC layer
//! shall use the same sequence number for the initial transmission and for
//! all retransmissions of a given MPDU", and that a sender advances the
//! value for each new MPDU, wrapping 0xf back to 0x1.
//!
//! So a sender repeating the sequence number it last used is retrying,
//! and a sender that has moved on has sent something new. Only the last
//! value each sender used matters, which makes this a small amount of
//! state and independent of timing.
//!
//! A routed frame keeps its source and sequence number across every hop,
//! but each hop changes the header and so the FCS. A retry is therefore a
//! repeat of the sequence number and the FCS together.
//!
//! This applies to singlecasts alone. Only a singlecast is acknowledged,
//! so only a singlecast is retransmitted — G.9959 8.1.5.1.4.2 has the ACK
//! request subfield ignored on every other MPDU type. Explorer frames and
//! broadcasts reuse sequence numbers freely, and reading those as retries
//! is simply wrong.
use std::collections::HashMap;

use crate::trace::TraceFrame;

/// Where a frame sits in a trace.
///
/// Frames have no absolute number — establishing one would mean counting
/// every frame from the start of the file — so they are addressed by the
/// record holding them and their position within it.
pub type FrameId = (u64, usize);

/// What a frame is, relative to earlier ones from the same sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Retransmission {
    /// How many times this MPDU has been seen before. Zero for the first.
    pub attempt: u32,
    /// The first transmission this one repeats, when it is a retry.
    pub original: Option<FrameId>,
}

impl Retransmission {
    pub fn is_retransmission(&self) -> bool {
        self.attempt > 0
    }
}

/// A sender, identified by its network and node id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Sender {
    home_id: u32,
    source: u16,
}

/// One distinct transmission of the last sequence number a sender used.
#[derive(Debug, Clone, Copy)]
struct Sent {
    fcs: Option<u16>,
    attempt: u32,
    /// The first frame that carried this sequence number and FCS.
    original: FrameId,
}

/// The last sequence number a sender used, and each transmission of it.
#[derive(Debug, Clone)]
struct LastSent {
    sequence: u8,
    sent: Vec<Sent>,
}

/// Tracks the sequence number each sender last used.
///
/// Frames must be offered in capture order.
#[derive(Debug, Default)]
pub struct RetransmitTracker {
    last: HashMap<Sender, LastSent>,
}

impl RetransmitTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Classify the next frame, which sits at `id`.
    ///
    /// Only singlecasts are considered. Anything else — an explorer frame,
    /// a broadcast, a beam, or a frame whose header did not decode — is
    /// never flagged and leaves no trace in what is known about a sender.
    pub fn observe(&mut self, frame: &TraceFrame, id: FrameId) -> Retransmission {
        if !frame.is_singlecast() {
            return Retransmission::default();
        }

        let (Some(home_id), Some(source), Some(sequence)) =
            (frame.home_id(), frame.source(), frame.sequence_number())
        else {
            return Retransmission::default();
        };

        let sender = Sender { home_id, source: source as u16 };
        let sequence = sequence as u8;

        let fcs = frame.fcs();
        let last = self.last.entry(sender).or_insert_with(|| LastSent { sequence, sent: Vec::new() });
        // A new sequence number is a new MPDU, so earlier transmissions
        // no longer matter.
        if last.sequence != sequence {
            last.sequence = sequence;
            last.sent.clear();
        }

        let (attempt, original) = match last.sent.iter_mut().find(|t| t.fcs == fcs) {
            // The same bytes again: a retry of the first such frame.
            Some(t) => {
                t.attempt += 1;
                (t.attempt, t.original)
            }
            None => {
                last.sent.push(Sent { fcs, attempt: 0, original: id });
                (0, id)
            }
        };

        Retransmission {
            attempt,
            original: (attempt > 0).then_some(original),
        }
    }

    /// Number of senders being tracked.
    pub fn senders(&self) -> usize {
        self.last.len()
    }

    /// Forget every sender.
    pub fn clear(&mut self) {
        self.last.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::frame_definition::{
        DecodedHeader,
        DecodedParam,
    };
    use crate::pti::Direction;

    /// A frame carrying just the fields retransmission detection reads.
    /// A singlecast carrying just the fields detection reads.
    fn frame(
        time_ms: i64,
        home: u32,
        src: u64,
        dst: u64,
        seq: u64,
        is_ack: bool,
    ) -> TraceFrame {
        frame_typed(time_ms, home, src, dst, seq, is_ack, None)
    }

    /// The same, with a chosen header type.
    fn frame_typed(
        time_ms: i64,
        home: u32,
        src: u64,
        dst: u64,
        seq: u64,
        is_ack: bool,
        header_key: Option<u8>,
    ) -> TraceFrame {
        fn param(name: &str, value: u64) -> DecodedParam {
            use crate::decoder::frame_definition::{
                BitSpan,
                ParamType,
            };
            DecodedParam {
                name: name.to_string(),
                text: name.to_string(),
                span: BitSpan { start_bit: 0, bits: 8 },
                value: Some(value),
                bytes: Vec::new(),
                symbol: None,
                param_type: ParamType::Number,
                children: Vec::new(),
            }
        }

        let mut properties2 = param("Properties2", seq);
        properties2.children.push(param("SequenceNumber", seq));

        TraceFrame {
            index: 1,
            time_ms,
            delta_ms: 0,
            direction: Direction::Rx,
            channel: 0,
            speed: 2,
            region: 1,
            rssi: 0,
            beam_count: None,
            mpdu: Vec::new(),
            header: Some(DecodedHeader {
                header_key: header_key.unwrap_or(if is_ack { 19 } else { 13 }),
                header_name: String::new(),
                header_text: String::new(),
                is_ack,
                is_routed: false,
                is_multicast: false,
                is_error: false,
                params: vec![
                    param("HomeID", home as u64),
                    param("SourceNodeID", src),
                    properties2,
                    param("DestinationNodeID", dst),
                ],
                payload_offset: 0,
                crc_ok: true,
            }),
            application: None,
        }
    }

    #[test]
    fn a_sender_repeating_its_sequence_number_is_retrying() {
        let mut t = RetransmitTracker::new();
        assert_eq!(t.observe(&frame(0, 1, 1, 2, 5, false), (0, 0)).attempt, 0);
        assert_eq!(t.observe(&frame(100, 1, 1, 2, 5, false), (0, 0)).attempt, 1);
        assert_eq!(t.observe(&frame(200, 1, 1, 2, 5, false), (0, 0)).attempt, 2);
    }

    #[test]
    fn a_retry_points_back_at_the_first_transmission() {
        let mut t = RetransmitTracker::new();
        let first = (2048, 0);

        let original = t.observe(&frame(0, 1, 1, 2, 5, false), first);
        assert_eq!(original.attempt, 0);
        assert_eq!(original.original, None, "the first send has nothing to point at");

        let second = t.observe(&frame(30, 1, 1, 2, 5, false), (3000, 0));
        assert_eq!(second.attempt, 1);
        assert_eq!(second.original, Some(first));

        // The third points at the first as well, not at the second, so
        // every retry links to where the exchange began.
        let third = t.observe(&frame(60, 1, 1, 2, 5, false), (4000, 1));
        assert_eq!(third.attempt, 2);
        assert_eq!(third.original, Some(first));
    }

    #[test]
    fn a_new_sequence_number_starts_a_new_original() {
        let mut t = RetransmitTracker::new();
        t.observe(&frame(0, 1, 1, 2, 5, false), (100, 0));
        t.observe(&frame(10, 1, 1, 2, 6, false), (200, 0));
        // A retry of the second frame points at the second, not the first.
        let retry = t.observe(&frame(20, 1, 1, 2, 6, false), (300, 0));
        assert_eq!(retry.original, Some((200, 0)));
    }

    #[test]
    fn only_singlecasts_are_considered() {
        // Explorer frames and broadcasts reuse sequence numbers freely,
        // and only a singlecast is acknowledged and therefore retried.
        for key in [10u8, 16, 31, 33, 37, 60] {
            let mut t = RetransmitTracker::new();
            t.observe(&frame_typed(0, 1, 1, 2, 5, false, Some(key)), (0, 0));
            let repeat =
                t.observe(&frame_typed(10, 1, 1, 2, 5, false, Some(key)), (1, 0));
            assert_eq!(repeat.attempt, 0, "header {key} should not be flagged");
        }
    }

    #[test]
    fn every_singlecast_variant_is_considered() {
        // SINGLECAST, SINGLECAST24, routed, and Long Range.
        for key in [13u8, 14, 22, 23, 70] {
            let mut t = RetransmitTracker::new();
            t.observe(&frame_typed(0, 1, 1, 2, 5, false, Some(key)), (0, 0));
            let repeat =
                t.observe(&frame_typed(10, 1, 1, 2, 5, false, Some(key)), (1, 0));
            assert_eq!(repeat.attempt, 1, "header {key} is a singlecast");
        }
    }

    #[test]
    fn a_broadcast_between_retries_does_not_disturb_them() {
        // Anything that is not a singlecast leaves no state behind.
        let mut t = RetransmitTracker::new();
        t.observe(&frame(0, 1, 1, 2, 5, false), (0, 0));
        t.observe(&frame_typed(5, 1, 1, 255, 9, false, Some(10)), (1, 0));
        assert_eq!(t.observe(&frame(10, 1, 1, 2, 5, false), (2, 0)).attempt, 1);
    }

    #[test]
    fn timing_does_not_matter() {
        // The rule is about the sequence number, not how long ago.
        let mut t = RetransmitTracker::new();
        t.observe(&frame(0, 1, 1, 2, 5, false), (0, 0));
        assert_eq!(t.observe(&frame(3_600_000, 1, 1, 2, 5, false), (0, 0)).attempt, 1);
    }

    #[test]
    fn a_new_sequence_number_is_a_new_frame() {
        let mut t = RetransmitTracker::new();
        assert_eq!(t.observe(&frame(0, 1, 1, 2, 5, false), (0, 0)).attempt, 0);
        assert_eq!(t.observe(&frame(10, 1, 1, 2, 6, false), (0, 0)).attempt, 0);
        // Returning to an earlier value still counts as new, because it
        // is not the one the sender last used.
        assert_eq!(t.observe(&frame(20, 1, 1, 2, 5, false), (0, 0)).attempt, 0);
    }

    #[test]
    fn the_destination_is_not_part_of_the_rule() {
        // A sender advances its sequence number per MPDU, whoever it is
        // addressed to, so the same value to a different node is a retry.
        let mut t = RetransmitTracker::new();
        assert_eq!(t.observe(&frame(0, 1, 1, 2, 5, false), (0, 0)).attempt, 0);
        assert_eq!(t.observe(&frame(10, 1, 1, 9, 5, false), (0, 0)).attempt, 1);
    }

    #[test]
    fn senders_are_tracked_separately() {
        let mut t = RetransmitTracker::new();
        assert_eq!(t.observe(&frame(0, 1, 1, 2, 5, false), (0, 0)).attempt, 0);
        // A different node in the same network.
        assert_eq!(t.observe(&frame(10, 1, 3, 2, 5, false), (0, 0)).attempt, 0);
        // And the same node id in a different network.
        assert_eq!(t.observe(&frame(20, 2, 1, 2, 5, false), (0, 0)).attempt, 0);
        assert_eq!(t.senders(), 3);
    }

    #[test]
    fn an_ack_from_the_other_node_does_not_disturb_the_sender() {
        let mut t = RetransmitTracker::new();
        t.observe(&frame(0, 1, 1, 2, 5, false), (0, 0));
        // Node 2 acknowledges; that is node 2's own sequence state.
        t.observe(&frame(5, 1, 2, 1, 5, true), (0, 0));
        // Node 1 repeating 5 is still a retry.
        assert_eq!(t.observe(&frame(10, 1, 1, 2, 5, false), (0, 0)).attempt, 1);
    }

    #[test]
    fn frames_without_the_fields_are_never_flagged() {
        let mut t = RetransmitTracker::new();
        let mut bare = frame(0, 1, 1, 2, 5, false);
        bare.header = None;
        assert_eq!(t.observe(&bare, (0, 0)).attempt, 0);
        assert_eq!(t.observe(&bare, (0, 0)).attempt, 0);
        // And they leave no state behind.
        assert_eq!(t.senders(), 0);
    }

    #[test]
    fn routed_hops_are_not_retransmissions() {
        let with_fcs = |fcs: u8| {
            let mut f = frame_typed(0, 1, 2, 3, 5, false, Some(22));
            f.speed = 1;
            f.mpdu = vec![0, fcs];
            f
        };
        let mut tracker = RetransmitTracker::new();
        // The same MPDU forwarded: same sequence number, new FCS each hop.
        assert_eq!(tracker.observe(&with_fcs(0xA1), (0, 0)).attempt, 0);
        assert_eq!(tracker.observe(&with_fcs(0xB2), (0, 1)).attempt, 0);
        // The first hop heard again is a real repeat, even after the second.
        let again = tracker.observe(&with_fcs(0xA1), (0, 2));
        assert_eq!(again.attempt, 1);
        assert_eq!(again.original, Some((0, 0)));
    }
}
