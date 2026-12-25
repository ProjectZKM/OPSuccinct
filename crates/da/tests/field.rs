//! The field arithmetic and the evaluation of a blob polynomial equal
//! `ark-ff`'s.
use ark_ff::{FftField, Field, PrimeField, Zero};
use metis_da::{
    BLOB_CAPACITY,
    fr::{Domain, Fr},
};
use metis_da_blob::BLOB_BYTES;

/// A blob carrying `used` pseudo-random payload bytes.
fn blob(seed: u64, used: usize) -> Box<[u8; BLOB_BYTES]> {
    let mut state = seed;
    let mut payload = vec![0u8; used];

    for byte in &mut payload {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *byte = (state >> 56) as u8;
    }

    let mut blob = Box::new([0u8; BLOB_BYTES]);

    for (element, chunk) in blob
        .as_chunks_mut::<32>()
        .0
        .iter_mut()
        .zip(payload.chunks(31))
    {
        element[1..1 + chunk.len()].copy_from_slice(chunk);
    }
    blob
}

/// A point on the domain returns the matching value, as in Metis.
#[test]
fn evaluation_at_a_root() {
    let domain = Domain::new();
    let mut values = vec![Fr::ZERO; 4096];
    values[3] = Fr::from_ark(ark_bls12_381::Fr::from(7u64));
    let omega = ark_bls12_381::Fr::get_root_of_unity(4096).unwrap();
    let point = Fr::from_ark(omega.pow([3072]));
    assert_eq!(domain.evaluate(&values, point), values[3]);
}

/// Both evaluations equal the barycentric formula in ark-ff, at zero and
/// other points off the domain, for dense, sparse and zero values.
#[test]
fn evaluation_matches_ark() {
    use ark_bls12_381::Fr as Ark;
    let domain = Domain::new();

    for (seed, used) in [(1, BLOB_CAPACITY), (2, 40), (0, 0)] {
        let blob = blob(seed, used);
        let elements = blob.as_chunks::<32>().0;
        let values: Vec<Fr> = elements.iter().map(Fr::from_element).collect();

        for z in [
            Ark::zero(),
            Ark::from(3u64),
            -Ark::from(2u64),
            Ark::from(u64::MAX).square(),
        ] {
            let sum: Ark = values
                .iter()
                .zip(&domain.roots)
                .map(|(v, root)| v.to_ark() * root.to_ark() / (z - root.to_ark()))
                .sum();
            let expected = sum * (z.pow([4096]) - Ark::from(1u64)) / Ark::from(4096u64);
            let point = Fr::from_ark(z);
            assert_eq!(domain.evaluate(&values, point).to_ark(), expected);
            assert_eq!(domain.evaluate_elements(elements, point).to_ark(), expected);
        }
    }

    // The wide reduction of the challenge.
    let wide: [u8; 64] = core::array::from_fn(|i| 255 - 3 * i as u8);
    assert_eq!(
        Fr::from_be_bytes_wide(&wide).to_ark(),
        ark_bls12_381::Fr::from_be_bytes_mod_order(&wide)
    );
    assert_eq!(
        Fr::from_be_bytes_wide(&[0xff; 64]).to_ark(),
        ark_bls12_381::Fr::from_be_bytes_mod_order(&[0xff; 64])
    );
}

#[test]
fn field_arithmetic_matches_ark() {
    let mut x = ark_bls12_381::Fr::from(3u64);
    let y = ark_bls12_381::Fr::get_root_of_unity(4096).unwrap();

    for _ in 0..50 {
        let (a, b) = (Fr::from_ark(x), Fr::from_ark(y));
        assert_eq!((a * b).to_ark(), x * y);
        assert_eq!((a + b).to_ark(), x + y);
        assert_eq!((a - b).to_ark(), x - y);
        assert_eq!((b - a).to_ark(), y - x);
        assert_eq!(a.inverse().to_ark(), x.inverse().unwrap());
        x = x * x + y;
    }

    assert_eq!(Fr::ZERO.inverse(), Fr::ZERO);
}
