// Compile the private CPU code as-is. Only the RNN portion of CommonState is needed.
use std::sync::OnceLock;

#[allow(dead_code)]
#[path = "../../../nnnoiseless/src/simd.rs"]
mod simd;
#[allow(dead_code)]
#[path = "../../../nnnoiseless/src/util.rs"]
pub(crate) mod util;

pub(crate) const NB_BANDS: usize = 22;
pub(crate) const NB_FEATURES: usize = 42;

pub(crate) struct CommonState {
    pub kernels: simd::Kernels,
}

pub(crate) fn common() -> &'static CommonState {
    static INSTANCE: OnceLock<CommonState> = OnceLock::new();
    INSTANCE.get_or_init(|| CommonState {
        kernels: simd::Kernels::detect(),
    })
}

// simd.rs also type-checks an unused DSP kernel. No band tables are instantiated.
pub(crate) struct Complex {
    re: f32,
    im: f32,
}
pub(crate) enum BandTables {}
impl BandTables {
    fn frac(&self) -> &[f32] {
        match *self {}
    }
    fn band_range(_: usize) -> std::ops::Range<usize> {
        unreachable!()
    }
}

#[allow(dead_code)]
pub(crate) mod rnn {
    include!("../../../nnnoiseless/src/rnn.rs");

    impl RnnModel {
        // Keep matvec's row-major layout, with a final row for biases. Construct
        // WGSL constants from the same validated v1/v2 model as the CPU.
        pub fn pack(&self) -> (String, Vec<f32>, usize) {
            use std::fmt::Write;
            let d = self.input_dense.nb_neurons;
            let v = self.vad_gru.nb_neurons;
            let n = self.noise_gru.nb_neurons;
            let s = self.denoise_gru.nb_neurons;
            let width = *[42, d, v, n, s].iter().max().unwrap();
            assert!(width <= 256, "one invocation per neuron, at most 256");
            println!("# d={d} v={v} n={n} s={s} workgroup={width}");
            let mut source = format!(
                "const D={d}u; const V={v}u; const N={n}u; const S={s}u; const WIDTH={width}u;\n"
            );
            // Sample exactly at util.rs's table knots (zero interpolation offset).
            let mut data: Vec<f32> = (0..=200).map(|i| tansig_approx(0.04 * i as f32)).collect();
            let mut layer = |name: &str, act: Activation, matrices: &[&Weights]| {
                writeln!(
                    source,
                    "const {name}={}u; const {name}_ACT={}u;",
                    data.len(),
                    act as u8
                )
                .unwrap();
                for w in matrices {
                    data.extend_from_slice(&w.data);
                }
            };
            for (name, l) in [
                ("DENSE", &self.input_dense),
                ("GAINS", &self.denoise_output),
                ("VAD", &self.vad_output),
            ] {
                layer(name, l.activation, &[&l.input_weights, &l.bias]);
            }
            for (name, l) in [
                ("VOICE", &self.vad_gru),
                ("NOISE", &self.noise_gru),
                ("SUPPRESS", &self.denoise_gru),
            ] {
                layer(
                    name,
                    l.activation,
                    &[&l.input_weights, &l.recurrent_weights, &l.bias],
                );
            }
            // Unroll matvec for all row counts used by the network. The driver
            // can then schedule independent loads across successive rows.
            let lengths = [0, 42, d, v, n, s, d + v, v + n];
            source.push_str("fn accumulate(init: f32, first: u32, len: u32, base: u32, stride: u32) -> f32 {\n    var sum = init;\n");
            for i in 0..*lengths.iter().max().unwrap() {
                if lengths.contains(&i) {
                    writeln!(source, "    if len == {i}u {{ return sum; }}").unwrap();
                }
                writeln!(
                    source,
                    "    sum += x[first + {i}u] * w[base + {i}u*stride];"
                )
                .unwrap();
            }
            source.push_str("    return sum;\n}\n");
            source.push_str(include_str!("rnn.wgsl"));
            (source, data, v + n + s)
        }
    }
}
