#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

#[must_use]
pub fn digest_to_hex(digest: &[u8; 32]) -> [u8; 64] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (index, &byte) in digest.iter().enumerate() {
        out[index * 2] = HEX[usize::from(byte >> 4)];
        out[index * 2 + 1] = HEX[usize::from(byte & 0x0F)];
    }
    out
}

#[derive(Clone, Debug)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    const INIT: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Self::INIT,
            buffer: [0; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut input: &[u8]) {
        self.total_len = self
            .total_len
            .checked_add(u64::try_from(input.len()).expect("slice len fits u64"))
            .expect("sha256 message length fits u64");
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(input.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&input[..take]);
            self.buffer_len += take;
            input = &input[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buffer[..input.len()].copy_from_slice(input);
            self.buffer_len = input.len();
        }
        assert!(self.buffer_len < 64);
    }

    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        assert!(self.buffer_len < 64);
        let bit_len = self
            .total_len
            .checked_mul(8)
            .expect("sha256 bit length fits u64");
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
        }
        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);
        let mut digest = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut schedule = [0u32; 64];
        for (index, &chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            schedule[index] = u32::from_be_bytes(chunk);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }
        let [
            mut r0,
            mut r1,
            mut r2,
            mut r3,
            mut r4,
            mut r5,
            mut r6,
            mut r7,
        ] = self.state;
        for (&round_k, &word) in Self::K.iter().zip(&schedule) {
            let s1 = r4.rotate_right(6) ^ r4.rotate_right(11) ^ r4.rotate_right(25);
            let ch = (r4 & r5) ^ ((!r4) & r6);
            let temp1 = r7
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(round_k)
                .wrapping_add(word);
            let s0 = r0.rotate_right(2) ^ r0.rotate_right(13) ^ r0.rotate_right(22);
            let maj = (r0 & r1) ^ (r0 & r2) ^ (r1 & r2);
            let temp2 = s0.wrapping_add(maj);

            r7 = r6;
            r6 = r5;
            r5 = r4;
            r4 = r3.wrapping_add(temp1);
            r3 = r2;
            r2 = r1;
            r1 = r0;
            r0 = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(r0);
        self.state[1] = self.state[1].wrapping_add(r1);
        self.state[2] = self.state[2].wrapping_add(r2);
        self.state[3] = self.state[3].wrapping_add(r3);
        self.state[4] = self.state[4].wrapping_add(r4);
        self.state[5] = self.state[5].wrapping_add(r5);
        self.state[6] = self.state[6].wrapping_add(r6);
        self.state[7] = self.state[7].wrapping_add(r7);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        let empty = digest_to_hex(&sha256(b""));
        assert_eq!(
            std::str::from_utf8(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let abc = digest_to_hex(&sha256(b"abc"));
        assert_eq!(
            std::str::from_utf8(&abc).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let two_blocks = digest_to_hex(&sha256(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
        ));
        assert_eq!(
            std::str::from_utf8(&two_blocks).unwrap(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn streaming_multi_chunk_update_matches_single_shot() {
        let message: Vec<u8> = (0u8..=200).collect();
        let expected = sha256(&message);

        for chunk_size in [1usize, 3, 7, 16, 55, 56, 63, 64, 65, 128] {
            let mut hasher = Sha256::new();
            hasher.update(b"");
            for chunk in message.chunks(chunk_size) {
                hasher.update(chunk);
                hasher.update(b"");
            }
            assert_eq!(
                hasher.finalize(),
                expected,
                "chunk_size={chunk_size} diverged from single-shot sha256"
            );
        }
    }
}
