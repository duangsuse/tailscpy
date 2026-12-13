#![cfg(feature = "enc")]
use hjvc::{Decoder, Encoder, Hint, Input, Packet};

#[test]
fn black_resync_replaces_stale_pixels_even_without_ops() {
    let mut tx = Encoder::new(32, 16, Default::default());
    let mut rx = Decoder::new(32, 16, 4);
    assert!(!tx.set_hint(Hint::Param("no_such_option", 1.)));
    assert!(!tx.set_hint(Hint::Param("zstd_level", f64::NAN)));
    let white = tx.enc(vec![u32::MAX; 512]).0.unwrap();
    rx.dec(&white).unwrap();
    let black = vec![0xff000000; 512];
    let _lost = tx.enc(black.clone());
    let reset = tx.enc(Input::Resync).0.unwrap();
    assert!(reset.reset && reset.ops.is_empty());
    assert_eq!(rx.dec(Packet::from(&reset)).unwrap(), black);
    assert_eq!(rx.hash(), reset.hash);
    assert_eq!(rx.dirty, Some([0, 0, 32, 16]));
    assert!(tx.enc(black).0.is_none());
}
