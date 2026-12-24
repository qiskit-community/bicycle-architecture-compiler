// Copyright contributors to the Bicycle Architecture Compiler project
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use bicycle_cliffords::decomposition::NativeMeasurementImpl;
use bicycle_cliffords::{CompleteMeasurementTable, PauliString};
use bicycle_common::{BicycleISA, Pauli, TGateData, TwoBases};

use crate::language::AnglePrecision;
use crate::small_angle::SingleRotation;
use crate::{architecture::PathArchitecture, operation::Operation};

use crate::basis_changer::BasisChanger;
use crate::small_angle;

use BicycleISA::{JointMeasure, Measure, TGate};

/// Construct GHZ state on a path architecture from start to end
fn ghz_meas(start: usize, blocks: usize) -> Vec<Operation> {
    assert!(blocks > 0);
    let end = start + blocks;
    let z1 = TwoBases::new(Pauli::Z, Pauli::I).unwrap();

    let mut ops = vec![];
    // Perform ZZ measurements on adjacent blocks. Alternating even then odd blocks.
    for r in (start..(end - 1))
        .step_by(2)
        .chain(((start + 1)..(end - 1)).step_by(2))
    {
        let op = vec![(r, JointMeasure(z1)), (r + 1, JointMeasure(z1))];
        ops.push(op);
    }

    ops
}

/// Compile a native measurement, including conjugating state preparation and measurement
fn rotation_instructions(native_measurement: &NativeMeasurementImpl) -> [BicycleISA; 5] {
    let mut ops = [BicycleISA::CSSInitPlus; 5];
    let pivot_pauli = native_measurement.measures().get_pauli(0);
    let (p0, p1) = pivot_pauli
        .anticommuting() // return 2-tuple of elements that anticommute with pivot_pauli, else `None`.
        .expect("Pivot measurement should not be identity.");
    ops[0] = Measure(TwoBases::new(p0, Pauli::I).unwrap());
    ops[1..4].copy_from_slice(&native_measurement.implementation());
    ops[4] = Measure(TwoBases::new(p1, Pauli::I).unwrap());
    ops
}

/// Extend basis to a multiple of 11
fn extend_basis<T>(basis: T) -> Vec<Pauli>
where
    T: IntoIterator<Item = Pauli>,
{
    let mut basis: Vec<Pauli> = basis.into_iter().collect();
    while !basis.len().is_multiple_of(11) {
        basis.push(Pauli::I);
    }

    assert!(basis.len().is_multiple_of(11));
    basis
}

fn select_basis_change(p_expected: Pauli, p_pivot: Pauli) -> BasisChanger {
    match (p_expected, p_pivot) {
        (Pauli::Z, Pauli::Z) | (Pauli::X, Pauli::X) | (Pauli::Y, Pauli::Y) => {
            BasisChanger::default()
        }
        (Pauli::Y, Pauli::X) => BasisChanger::new(Pauli::Y, p_pivot, Pauli::Z).unwrap(),
        (Pauli::Y, Pauli::Z) => BasisChanger::new(Pauli::Y, p_pivot, Pauli::X).unwrap(),
        (Pauli::X, Pauli::Z) => BasisChanger::new(p_pivot, Pauli::Y, Pauli::X).unwrap(),
        (Pauli::X, Pauli::Y) => BasisChanger::new(p_pivot, Pauli::Z, Pauli::X).unwrap(),
        (Pauli::Z, Pauli::Y) => unreachable!(), // Cannot change joint ZZ to ZY.
        (Pauli::Z, Pauli::X) => BasisChanger::new(Pauli::Z, Pauli::Y, p_pivot).unwrap(),
        (_, Pauli::I) => unreachable!(),
        (Pauli::I, _) => unreachable!(),
    }
}

/// Stores the basis change that is applied to each block
struct BlockBases(pub Vec<BasisChanger>);

impl BlockBases {
    fn change_basis(&self, op: Operation) -> Operation {
        op.into_iter()
            .map(|(block_i, isa)| (block_i, self.0[block_i].change_isa(isa)))
            .collect()
    }
}

/// Compile a Pauli measurement to ISA instructions
pub fn compile_measurement(
    architecture: &PathArchitecture,
    measurement_table: &CompleteMeasurementTable,
    basis: Vec<Pauli>,
) -> Vec<Operation> {
    let mut ops: Vec<Operation> = vec![];
    let n = architecture.data_blocks();

    let x1 = TwoBases::new(Pauli::X, Pauli::I).unwrap();
    let y1 = TwoBases::new(Pauli::Y, Pauli::I).unwrap();

    let basis = extend_basis(basis);

    // Find implementation for each block
    let block_instrs = basis.as_chunks::<11>().0.iter().map(|paulis| {
        // Only apply a controlled-Pauli if its non-trivial
        if paulis.iter().all(|p| *p == Pauli::I) {
            (None, BasisChanger::default())
        } else {
            let mut ps = vec![Pauli::I];
            ps.extend_from_slice(paulis);
            let p: PauliString = (&ps[..]).try_into().unwrap();
            let meas_impl = measurement_table.min_data(p);

            // Y |-> p_pivot.
            let p_pivot = meas_impl.measures().get_pauli(0);
            let changer = select_basis_change(Pauli::Y, p_pivot);
            (Some(meas_impl), changer)
        }
    });

    let (meas_impls, basis_changes): (Vec<_>, Vec<_>) = block_instrs.unzip();
    let block_basis = BlockBases(basis_changes);
    assert!(meas_impls.len() <= n);

    // Apply rotations to blocks that have nontrivial rotations (requires use of pivot)
    for (block_i, meas_impl) in meas_impls
        .iter()
        .enumerate()
        .filter_map(|(i, opt)| opt.as_ref().map(|val| (i, val)))
    {
        for nat_measure in meas_impl.rotations() {
            ops.extend(
                rotation_instructions(nat_measure)
                    .into_iter()
                    .map(|op| vec![(block_i, op)]),
            )
        }
    }

    // Prepare initial state
    // TODO: Prepare state only on qubits that are in the range of the measurement
    ops.extend(
        (0..n)
            .map(|block_i| vec![(block_i, Measure(x1))])
            .map(|o| block_basis.change_basis(o)),
    );

    // Apply native measurements on nontrivial blocks
    // Do _not_ change basis
    for (block_i, meas_impl) in meas_impls
        .iter()
        .enumerate()
        .filter_map(|(i, opt)| opt.as_ref().map(|val| (i, val)))
    {
        for isa in meas_impl.base_measurement().implementation() {
            ops.push(vec![(block_i, isa)]);
        }
    }

    // Find the range for which we need to prepare a GHZ state
    let first_nontrivial = meas_impls.iter().position(|rot| !rot.is_none()).unwrap();
    let last_nontrivial = meas_impls.iter().rposition(|rot| !rot.is_none()).unwrap();
    let mut middle_ops = ghz_meas(first_nontrivial, last_nontrivial - first_nontrivial + 1);

    // Uncompute GHZ
    for (block_i, opt) in meas_impls.iter().enumerate() {
        match opt {
            None => middle_ops.push(vec![(block_i, Measure(x1))]), // was trivial
            Some(_) => middle_ops.push(vec![(block_i, Measure(y1))]),
        }
    }
    // Change basis on middle ops
    ops.extend(
        middle_ops
            .into_iter()
            .map(|op| block_basis.change_basis(op)),
    );

    // Undo rotations on non-trivial blocks
    for (block_i, meas_impl) in meas_impls
        .iter()
        .enumerate()
        .filter_map(|(i, opt)| opt.as_ref().map(|val| (i, val)))
    {
        for nat_measure in meas_impl.rotations().iter().rev() {
            ops.extend(
                rotation_instructions(nat_measure)
                    .into_iter()
                    .map(|op| vec![(block_i, op)]),
            )
        }
    }

    ops
}

/// Compile a Pauli rotation of some rational angle to Operations
pub fn compile_rotation(
    architecture: &PathArchitecture,
    measurement_table: &CompleteMeasurementTable,
    basis: Vec<Pauli>,
    angle: AnglePrecision,
    accuracy: AnglePrecision,
) -> Vec<Operation> {
    let mut ops: Vec<Operation> = vec![];
    let n = architecture.data_blocks();
    assert!(n > 0);
    let basis = extend_basis(basis);

    let z1 = TwoBases::new(Pauli::Z, Pauli::I).unwrap();
    let x1 = TwoBases::new(Pauli::X, Pauli::I).unwrap();
    let y1 = TwoBases::new(Pauli::Y, Pauli::I).unwrap();

    // Find implementation for each block
    let block_instrs = basis
        .as_chunks::<11>()
        .0
        .iter()
        .enumerate()
        .map(|(block_i, paulis)| {
            // Only apply a controlled-Pauli if its non-trivial
            if paulis.iter().all(|p| *p == Pauli::I) {
                (None, BasisChanger::default())
            } else {
                let mut ps = vec![Pauli::I];
                ps.extend_from_slice(paulis);
                let p: PauliString = (&ps[..]).try_into().unwrap();
                let meas_impl = measurement_table.min_data(p);

                let p_pivot = meas_impl.measures().get_pauli(0);

                let changer = if block_i < n - 1 {
                    // Y |-> p_pivot.
                    select_basis_change(Pauli::Y, p_pivot)
                } else {
                    // magic module next to factory
                    // X |-> p_pivot
                    select_basis_change(Pauli::X, p_pivot)
                };

                (Some(measurement_table.min_data(p)), (changer))
            }
        });
    let (meas_impls, basis_changes): (Vec<_>, Vec<_>) = block_instrs.unzip();
    let block_basis = BlockBases(basis_changes);
    assert!(meas_impls.len() <= n);

    // Apply pre-rotations on all blocks if they are non-trivial
    for (block_i, meas_impl) in meas_impls
        .iter()
        .enumerate()
        // Skip None values
        .filter_map(|(i, opt)| opt.as_ref().map(|val| (i, val)))
    {
        for nat_measure in meas_impl.rotations() {
            ops.extend(
                rotation_instructions(nat_measure)
                    .into_iter()
                    .map(|op| vec![(block_i, op)]),
            )
        }
    }

    // Prepare pivot qubits

    let last_prep = if matches!(meas_impls.get(n - 1), Some(Some(_))) {
        Measure(y1)
    } else {
        Measure(x1)
    };
    ops.extend(
        (0..(n - 1))
            .map(|block_i| vec![(block_i, Measure(x1))])
            .chain(std::iter::once(vec![(n - 1, last_prep)]))
            .map(|op| block_basis.change_basis(op)),
    );

    // Apply native measurements on nontrivial blocks
    // Do _not_ apply basis change
    for (block_i, meas_impl) in meas_impls
        .iter()
        .enumerate()
        .filter_map(|(i, opt)| opt.as_ref().map(|val| (i, val)))
    {
        for isa in meas_impl.base_measurement().implementation() {
            ops.push(vec![(block_i, isa)]);
        }
    }

    // Find the range for which we need to prepare a GHZ state
    let first_nontrivial = meas_impls
        .iter()
        .position(|support| !support.is_none())
        .unwrap_or(n - 1);
    // Prepare GHZ up to and including the magic block
    let mut middle_ops = ghz_meas(first_nontrivial, n - first_nontrivial);

    // Apply small-angle X(φ) rotation on block n
    // TODO: Ignore compile-time Clifford corrections
    let (rots, _cliffords) = small_angle::synthesize_angle_x(angle, accuracy);
    for rot in rots {
        let tgate_data = match rot {
            SingleRotation::Z { dagger } => TGateData::new(Pauli::Z, false, dagger),
            SingleRotation::X { dagger } => TGateData::new(Pauli::X, false, dagger),
        }
        .unwrap();
        middle_ops.push(vec![(n - 1, TGate(tgate_data))]);
    }

    // Uncompute GHZ state by local measurements on all data blocks (even if they had trivial rotations)
    for (block_i, opt) in meas_impls.iter().enumerate().take(n - 1) {
        match opt {
            None => middle_ops.push(vec![(block_i, Measure(x1))]),
            Some(_) => middle_ops.push(vec![(block_i, Measure(y1))]),
        }
    }
    // The last block uncomputes by Z measurement
    middle_ops.push(vec![(n - 1, Measure(z1))]);

    // Change basis on middle_ops
    ops.extend(
        middle_ops
            .into_iter()
            .map(|op| block_basis.change_basis(op)),
    );

    // Undo rotations on non-trivial blocks
    for (block_i, meas_impl) in meas_impls
        .iter()
        .enumerate()
        .filter_map(|(i, opt)| opt.as_ref().map(|val| (i, val)))
    {
        for nat_measure in meas_impl.rotations().iter().rev() {
            ops.extend(
                rotation_instructions(nat_measure)
                    .into_iter()
                    .map(|op| vec![(block_i, op)]),
            )
        }
    }

    ops
}

#[cfg(test)]
mod tests {

    use std::sync::LazyLock;

    use crate::operation::Operations;

    use super::*;

    use bicycle_common::Pauli::{I, X, Y, Z};

    use bicycle_cliffords::{
        GROSS_MEASUREMENT, MeasurementTableBuilder, native_measurement::NativeMeasurement,
    };
    use rand::{
        distr::{Distribution, StandardUniform},
        seq::IndexedRandom,
    };

    const ACCURACY: AnglePrecision = AnglePrecision::lit("1e-10");

    static GROSS_TABLE: LazyLock<CompleteMeasurementTable> = LazyLock::new(|| {
        let mut builder = MeasurementTableBuilder::new(NativeMeasurement::all(), GROSS_MEASUREMENT);
        builder.build();
        builder.complete().expect("Table building should succeed")
    });
    // static GROSS_TABLE: LazyLock<CompleteMeasurementTable> = LazyLock::new(|| {
    //     let table_path = Path::new("../../data/table_gross");
    //     crate::deserialize_table(table_path).expect("Should be able to deserialize table")
    // });

    /// Convert a native measurement to a list of Operations
    fn native_instructions(
        block: usize,
        native_measurement: &NativeMeasurementImpl,
    ) -> Vec<Operation> {
        native_measurement
            .implementation()
            .into_iter()
            .map(|isa| vec![(block, isa)])
            .collect()
    }

    /// Find a random minimal implementation (as given by the measurement table) of a native measurement.
    fn random_min_native_measurement(
        measurement_table: &CompleteMeasurementTable,
    ) -> NativeMeasurementImpl {
        let mut native_measurements = vec![];
        // Generate 4^11 Paulis
        for i in 1..4_usize.pow(11) {
            let mut bits = i;
            let mut ps: Vec<Pauli> = vec![Pauli::I];
            for _ in 0..11 {
                let p_bits = bits & 3;
                bits >>= 2;
                ps.push(
                    p_bits
                        .try_into()
                        .expect("Should be able to convert 2 bits to Pauli"),
                );
            }

            let pauli_arr: [Pauli; 12] = ps.try_into().unwrap();
            let p: PauliString = (&pauli_arr).into();

            let meas_impl = measurement_table.min_data(p);
            if meas_impl.rotations().is_empty() {
                native_measurements.push(*meas_impl.base_measurement());
            }
        }

        *native_measurements.choose(&mut rand::rng()).unwrap()
    }

    // #[allow(dead_code)]
    // fn find_native_gates() {
    //     for i in 1..4_u32.pow(11) {
    //         let x = (i << 1) | 1; // Set X_0
    //         let p: PauliString = PauliString(x);
    //         let meas_impl = MEASUREMENT_IMPLS.implementation(p);

    //         let x_bits = p.0 & ((1 << 12) - 1);
    //         let z_bits = (p.0 & !((1 << 12) - 1)) >> 12;
    //         let any_bits = x_bits | z_bits;

    //         if meas_impl.rotations().is_empty() && any_bits.count_ones() == 1 {
    //             println!("{}", p);
    //         }
    //     }
    // }

    /// Generate random non-trivial PauliStrings acting on 11 qubits
    fn random_nontrivial_paulistrings() -> impl Iterator<Item = PauliString> {
        StandardUniform
            .sample_iter(rand::rng())
            .map(|p: PauliString| p.zero_pivot())
            .filter(|p| p.0 != 0)
    }

    #[test]
    fn test_extend_basis() {
        let mut basis = vec![Y];
        basis = extend_basis(basis);
        let expected = vec![Y, I, I, I, I, I, I, I, I, I, I];
        assert_eq!(expected, basis);

        let mut basis = vec![I, I, I, I, I, Y];
        basis = extend_basis(basis);
        let expected = vec![I, I, I, I, I, Y, I, I, I, I, I];
        assert_eq!(expected, basis);
    }

    #[test]
    fn test_ghz_meas() {
        let z1 = TwoBases::new(Pauli::Z, Pauli::I).unwrap();
        let arch = PathArchitecture { data_blocks: 2 };

        let ops = ghz_meas(0, arch.data_blocks());

        // One joint operation
        let joint_ops: Vec<_> = ops.iter().filter(|op| op.len() == 2).collect();
        assert_eq!(1, joint_ops.len());

        let zz_meas = vec![(0, JointMeasure(z1)), (1, JointMeasure(z1))];
        assert_eq!(&zz_meas, joint_ops[0]);
    }

    #[test]
    fn basis_change() {
        for p_expected in [X, Y, Z] {
            for p_pivot in [X, Y, Z] {
                if p_expected == Z && p_pivot == Y {
                    continue;
                }
                let changer = select_basis_change(p_expected, p_pivot);

                assert!(changer.change_pauli(Z) != Y);
                assert_eq!(p_pivot, changer.change_pauli(p_expected));
            }
        }
    }

    mod measurement {

        use std::error::Error;

        use super::*;

        /// State prep for nontrivial measurement
        fn prep() -> impl Iterator<Item = Operation> {
            std::iter::repeat(Measure(TwoBases::new(Pauli::X, Pauli::I).unwrap()))
                .enumerate()
                .map(|e| vec![e])
        }

        /// State prep for nontrivial measurement
        fn unprep() -> impl Iterator<Item = Operation> {
            std::iter::repeat(Measure(TwoBases::new(Pauli::Y, Pauli::I).unwrap()))
                .enumerate()
                .map(|e| vec![e])
        }

        #[test]
        fn compile_native_joint_measurement() -> Result<(), Box<dyn Error>> {
            let arch = PathArchitecture { data_blocks: 2 };
            let meas0 = random_min_native_measurement(&GROSS_TABLE);
            let basis0: [Pauli; 12] = meas0.measures().into();
            let basis_change0 = select_basis_change(Y, basis0[0]);
            let meas1 = random_min_native_measurement(&GROSS_TABLE);
            let basis1: [Pauli; 12] = meas1.measures().into();
            let basis_change1 = select_basis_change(Y, basis1[0]);
            let block_bases = BlockBases(vec![basis_change0, basis_change1]);

            // Drop pivots
            let basis: Vec<Pauli> = basis0[1..]
                .iter()
                .chain(basis1[1..].iter())
                .copied()
                .collect();
            let ops = Operations(compile_measurement(&arch, &GROSS_TABLE, basis));
            println!("Compiled: {ops}");

            // One joint operation
            let joint_ops: Vec<_> = ops.0.iter().filter(|op| op.len() == 2).collect();
            assert_eq!(1, joint_ops.len());

            let mut expected: Vec<Operation> = prep()
                .take(2)
                .map(|o| block_bases.change_basis(o))
                .collect();
            expected.append(&mut native_instructions(0, &meas0));
            expected.append(&mut native_instructions(1, &meas1));
            expected.extend(
                ghz_meas(0, arch.data_blocks())
                    .into_iter()
                    .map(|o| block_bases.change_basis(o)),
            );
            expected.extend(unprep().take(2).map(|o| block_bases.change_basis(o)));

            let expected = Operations(expected);

            println!("Expected {expected}");

            for (op0, op1) in expected.0.iter().zip(ops.0.iter()) {
                assert_eq!(op0, op1);
            }

            assert_eq!(expected, ops);

            Ok(())
        }

        #[test]
        fn compile_multiblock() -> Result<(), Box<dyn Error>> {
            for blocks in 2..10 {
                let arch = PathArchitecture {
                    data_blocks: blocks,
                };
                // Requires 1 rotation
                let ps: Vec<_> = random_nontrivial_paulistrings().take(blocks).collect();
                let implementations: Vec<_> = ps.iter().map(|p| GROSS_TABLE.min_data(*p)).collect();
                let change_bases: Vec<_> = implementations
                    .iter()
                    .map(|meas_impl| {
                        let p_pivot = meas_impl.measures().get_pauli(0);
                        // Expect Y ⊗ P
                        select_basis_change(Pauli::Y, p_pivot)
                    })
                    .collect();
                let block_basis = BlockBases(change_bases);
                let basis: Vec<Pauli> = ps
                    .into_iter()
                    // Drop the pivot Pauli
                    .flat_map(|p| <[Pauli; 12]>::from(p).into_iter().skip(1))
                    .collect();

                let ops = Operations(compile_measurement(&arch, &GROSS_TABLE, basis));
                println!("Compiled: {ops}");

                let mut expected: Vec<Operation> = vec![];

                // pre-rotations
                for (block_i, meas_impl) in implementations.iter().enumerate() {
                    for rot in meas_impl.rotations() {
                        let operations = rotation_instructions(rot)
                            .into_iter()
                            .map(|instr| vec![(block_i, instr)]);
                        expected.extend(operations);
                    }
                }

                expected.extend(prep().take(blocks).map(|op| block_basis.change_basis(op)));

                // measurements
                for (block_i, meas_impl) in implementations.iter().enumerate() {
                    expected.extend(native_instructions(block_i, meas_impl.base_measurement()));
                }
                expected.extend(
                    ghz_meas(0, arch.data_blocks())
                        .into_iter()
                        .map(|op| block_basis.change_basis(op)),
                );
                expected.extend(unprep().take(blocks).map(|op| block_basis.change_basis(op)));
                // post-rotations
                for (block_i, meas_impl) in implementations.iter().enumerate() {
                    for rot in meas_impl.rotations().iter().rev() {
                        let operations = rotation_instructions(rot)
                            .into_iter()
                            .map(|instr| vec![(block_i, instr)]);
                        expected.extend(operations);
                    }
                }
                let expected = Operations(expected);
                println!("Expected {expected}");

                for (op0, op1) in expected.0.iter().zip(ops.0.iter()) {
                    assert_eq!(op0, op1);
                }

                assert_eq!(expected, ops);
            }

            Ok(())
        }
    }

    mod rotation {

        use std::error::Error;

        use super::*;

        /// State prep for nontrivial rotation
        fn prep(blocks: usize) -> impl Iterator<Item = Operation> {
            let y1 = TwoBases::new(Pauli::Y, Pauli::I).unwrap();
            let x1 = TwoBases::new(Pauli::X, Pauli::I).unwrap();
            let mut out = vec![x1; blocks];
            out[blocks - 1] = y1;
            out.into_iter().map(Measure).enumerate().map(|e| vec![e])
        }

        /// State measurement for nontrivial rotation
        fn unprep(blocks: usize) -> impl Iterator<Item = Operation> {
            let y1 = TwoBases::new(Pauli::Y, Pauli::I).unwrap();
            let z1 = TwoBases::new(Pauli::Z, Pauli::I).unwrap();
            let mut out = vec![y1; blocks];
            out[blocks - 1] = z1;
            out.into_iter().map(Measure).enumerate().map(|e| vec![e])
        }

        #[test]
        fn compile_native_rotation() -> Result<(), Box<dyn Error>> {
            let arch = PathArchitecture { data_blocks: 1 };
            let meas = random_min_native_measurement(&GROSS_TABLE);

            let ps: [Pauli; 12] = meas.measures().into();
            let basis_change0 = select_basis_change(X, ps[0]);
            let block_basis = BlockBases(vec![basis_change0]);
            let basis: Vec<Pauli> = ps[1..].to_vec();
            dbg!(&basis);

            let ops = Operations(compile_rotation(
                &arch,
                &GROSS_TABLE,
                basis,
                small_angle::T_ANGLE,
                ACCURACY,
            ));
            println!("Compiled: {ops}");

            let mut expected: Vec<_> = prep(1).map(|o| block_basis.change_basis(o)).collect();
            expected.extend(meas.implementation().map(|isa| vec![(0, isa)]));
            expected.push(block_basis.change_basis(vec![(
                0,
                TGate(TGateData::new(Pauli::X, false, false).unwrap()),
            )]));
            expected.extend(unprep(1).map(|o| block_basis.change_basis(o)));
            let expected = Operations(expected);
            println!("Expected: {expected}");

            assert_eq!(expected, ops);

            Ok(())
        }

        #[test]
        fn compile_multiblock() -> Result<(), Box<dyn Error>> {
            for blocks in 2..10 {
                let arch = PathArchitecture {
                    data_blocks: blocks,
                };
                let ps: Vec<_> = random_nontrivial_paulistrings().take(blocks).collect();
                let implementations: Vec<_> = ps.iter().map(|p| GROSS_TABLE.min_data(*p)).collect();
                let block_bases: Vec<_> = implementations
                    .iter()
                    .enumerate()
                    .map(|(block_i, meas_impl)| {
                        let p_pivot = meas_impl.measures().get_pauli(0);
                        if block_i < blocks - 1 {
                            select_basis_change(Y, p_pivot)
                        } else {
                            select_basis_change(X, p_pivot)
                        }
                    })
                    .collect();
                let block_basis = BlockBases(block_bases);

                let basis: Vec<Pauli> = ps
                    .into_iter()
                    // Drop the pivot Pauli
                    .flat_map(|p| <[Pauli; 12]>::from(p).into_iter().skip(1))
                    .collect();

                let ops = Operations(compile_rotation(
                    &arch,
                    &GROSS_TABLE,
                    basis,
                    small_angle::T_ANGLE,
                    ACCURACY,
                ));
                println!("Compiled: {ops}");

                let mut expected: Vec<Operation> = vec![];

                // pre-rotations
                for (block_i, meas_impl) in implementations.iter().enumerate() {
                    for rot in meas_impl.rotations() {
                        let operations = rotation_instructions(rot)
                            .into_iter()
                            .map(|instr| vec![(block_i, instr)]);
                        expected.extend(operations);
                    }
                }

                expected.extend(prep(blocks).map(|op| block_basis.change_basis(op)));

                // measurements
                for (block_i, meas_impl) in implementations.iter().enumerate() {
                    expected.extend(native_instructions(block_i, meas_impl.base_measurement()));
                }

                let mut middle_ops = ghz_meas(0, arch.data_blocks());
                middle_ops.push(vec![(
                    blocks - 1,
                    TGate(TGateData::new(Pauli::X, false, false).unwrap()),
                )]);
                middle_ops.extend(unprep(blocks));
                expected.extend(
                    middle_ops
                        .into_iter()
                        .map(|op| block_basis.change_basis(op)),
                );

                // post-rotations
                for (block_i, meas_impl) in implementations.iter().enumerate() {
                    for rot in meas_impl.rotations().iter().rev() {
                        let operations = rotation_instructions(rot)
                            .into_iter()
                            .map(|instr| vec![(block_i, instr)]);
                        expected.extend(operations);
                    }
                }
                let expected = Operations(expected);
                println!("Expected {expected}");

                for (i, (op0, op1)) in expected.0.iter().zip(ops.0.iter()).enumerate() {
                    assert_eq!(op0, op1, "Unequal at index {i}");
                }

                assert_eq!(expected, ops);
            }

            Ok(())
        }

        fn native_meas(skip: usize) -> NativeMeasurementImpl {
            let mut found = 0;
            for i in 1..4_usize.pow(11) {
                let (mut bits, mut ps) = (i, [I; 12]);
                for p in &mut ps[1..] {
                    *p = (bits & 3).try_into().unwrap();
                    bits >>= 2;
                }
                let m = GROSS_TABLE.min_data(PauliString::from(&ps));
                if m.rotations().is_empty() && {
                    let hit = found == skip;
                    found += 1;
                    hit
                } {
                    return *m.base_measurement();
                }
            }
            panic!("missing native measurement");
        }

        fn apply_pauli(sv: &[(f64, f64)], ops: &[(usize, Pauli)]) -> Vec<(f64, f64)> {
            let mut out = sv.to_vec();
            for &(q, p) in ops {
                let bit = 1usize << q;
                let mut next = vec![(0.0, 0.0); out.len()];
                for (i, &(re, im)) in out.iter().enumerate() {
                    let (j, one) = (i ^ bit, i & bit != 0);
                    let (dst, v) = match (p, one) {
                        (I, _) => (i, (re, im)),
                        (Z, false) => (i, (re, im)),
                        (Z, true) => (i, (-re, -im)),
                        (X, _) => (j, (re, im)),
                        (Y, false) => (j, (-im, re)),
                        (Y, true) => (j, (im, -re)),
                    };
                    next[dst] = (next[dst].0 + v.0, next[dst].1 + v.1);
                }
                out = next;
            }
            out
        }

        fn basis_orientation(b: BasisChanger) -> f64 {
            match (b.change_pauli(X), b.change_pauli(Y), b.change_pauli(Z)) {
                (X, Y, Z) | (Y, Z, X) | (Z, X, Y) => 1.0,
                _ => -1.0,
            }
        }

        fn cmul(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
            (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
        }

        fn replay_two_block(nontrivial_last: bool, angle: AnglePrecision) {
            let (m0, m1) = (native_meas(0), native_meas(1));
            let (ps0, ps1): ([Pauli; 12], [Pauli; 12]) =
                (m0.measures().into(), m1.measures().into());
            let s0 = basis_orientation(select_basis_change(Y, ps0[0]));
            let s1 = basis_orientation(select_basis_change(X, ps1[0]));
            let mut basis = ps0[1..].to_vec();
            basis.extend_from_slice(if nontrivial_last { &ps1[1..] } else { &[I; 11] });
            let ops = compile_rotation(
                &PathArchitecture { data_blocks: 2 },
                &GROSS_TABLE,
                basis,
                angle,
                ACCURACY,
            );
            let (theta, p0_q, p1_q) = (angle.to_num::<f64>(), 1usize, 2usize);
            let data_q: &[usize] = if nontrivial_last { &[0, 3] } else { &[0] };
            let (nq, nd) = (2 + data_q.len(), data_q.len());
            let nat0: Vec<_> = m0
                .implementation()
                .into_iter()
                .map(|o| vec![(0, o)])
                .collect();
            let nat1: Vec<_> = m1
                .implementation()
                .into_iter()
                .map(|o| vec![(1, o)])
                .collect();

            // Lower ops to (tag, pauli_list) projections and T rotations.
            // Tags: 0=p0, 1=p1, 2=n0, 3=n1, 4=j, 5=u0, 6=u1, 7=T.
            let mut steps = Vec::new();
            let (mut i, mut saw_t, mut s0_seen, mut s1_seen) = (0, false, false, false);
            while i < ops.len() {
                if !s0_seen && ops[i..].starts_with(&nat0) {
                    steps.push((2u8, vec![(p0_q, ps0[0]), (0, Z)], 0.0));
                    (s0_seen, i) = (true, i + nat0.len());
                } else if nontrivial_last && !s1_seen && ops[i..].starts_with(&nat1) {
                    steps.push((3u8, vec![(p1_q, ps1[0]), (3, Z)], 0.0));
                    (s1_seen, i) = (true, i + nat1.len());
                } else {
                    match ops[i].as_slice() {
                        [(b, Measure(tb))] => {
                            let tag = match (*b, saw_t) {
                                (0, false) => 0,
                                (1, false) => 1,
                                (0, true) => 5,
                                _ => 6,
                            };
                            steps.push((
                                tag,
                                vec![(if *b == 0 { p0_q } else { p1_q }, tb.get_basis_1())],
                                0.0,
                            ));
                        }
                        [(0, JointMeasure(t0)), (1, JointMeasure(t1))] => {
                            steps.push((
                                4,
                                vec![(p0_q, t0.get_basis_1()), (p1_q, t1.get_basis_1())],
                                0.0,
                            ));
                        }
                        [(1, TGate(td))] => {
                            saw_t = true;
                            let ang = if td.adjoint {
                                -std::f64::consts::FRAC_PI_4
                            } else {
                                std::f64::consts::FRAC_PI_4
                            };
                            steps.push((7, vec![(p1_q, td.get_basis())], ang));
                        }
                        other => panic!("unexpected op: {other:?}"),
                    }
                    i += 1;
                }
            }
            assert!(s0_seen && (!nontrivial_last || s1_seen) && saw_t);

            let mut init = vec![(0.0, 0.0); 1usize << nq];
            let norm = 1.0 / ((1usize << nd) as f64).sqrt();
            for (k, a) in init.iter_mut().enumerate() {
                if k & ((1 << p0_q) | (1 << p1_q)) == 0 {
                    *a = (norm, 0.0);
                }
            }
            let mut branches = vec![(init, [1.0_f64; 7])];
            for (tag, ps, ang) in &steps {
                let mut next = Vec::new();
                for (sv, rec) in branches {
                    let psv = apply_pauli(&sv, ps);
                    if *tag == 7 {
                        let (c, s) = ((0.5 * ang).cos(), (0.5 * ang).sin());
                        let out = sv
                            .iter()
                            .zip(&psv)
                            .map(|(&a, &b)| (c * a.0 - s * b.1, c * a.1 + s * b.0))
                            .collect();
                        next.push((out, rec));
                    } else {
                        for sg in [1.0, -1.0] {
                            let out: Vec<_> = sv
                                .iter()
                                .zip(&psv)
                                .map(|(&a, &b)| (0.5 * (a.0 + sg * b.0), 0.5 * (a.1 + sg * b.1)))
                                .collect();
                            if out.iter().map(|&(r, m)| r * r + m * m).sum::<f64>() > 1e-18 {
                                let mut r2 = rec;
                                r2[*tag as usize] = sg;
                                next.push((out, r2));
                            }
                        }
                    }
                }
                branches = next;
            }
            let total: f64 = branches
                .iter()
                .flat_map(|b| &b.0)
                .map(|&(r, m)| r * r + m * m)
                .sum();
            assert!((total - 1.0).abs() < 1e-12, "incomplete Kraus map: {total}");

            let pmask = (1usize << p0_q) | (1usize << p1_q);
            for (sv, r) in &branches {
                let (pv, _) = (0..4)
                    .map(|p| ((p & 1) << p0_q) | ((p >> 1) << p1_q))
                    .map(|m| {
                        (
                            m,
                            (0..sv.len())
                                .filter(|&k| k & pmask == m)
                                .map(|k| sv[k].0 * sv[k].0 + sv[k].1 * sv[k].1)
                                .sum::<f64>(),
                        )
                    })
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .unwrap();
                let amps: Vec<_> = (0..(1usize << nd))
                    .map(|d| {
                        let idx = data_q
                            .iter()
                            .enumerate()
                            .fold(pv, |acc, (k, &q)| acc | (((d >> k) & 1) << q));
                        sv[idx]
                    })
                    .collect();
                // Exact outcome-determined ratios matching R_{P_b}(+-pi/2) * exp(i * sign * theta/2 * P).
                let c0 = (0.0, s0 * r[0] * r[2] * r[4] * r[6]);
                let c1 = (0.0, -s1 * r[1] * r[3] * r[6]);
                let rot_sign = r[2] * r[5] * if nontrivial_last { r[3] } else { r[1] };
                let ph = ((-rot_sign * theta).cos(), (-rot_sign * theta).sin());
                let ref_norm = (amps[0].0 * amps[0].0 + amps[0].1 * amps[0].1).sqrt();
                assert!(ref_norm > 1e-9, "zero reference amplitude");
                for (d, &(ar, ai)) in amps.iter().enumerate() {
                    let ratio = match d {
                        0 => (1.0, 0.0),
                        1 => cmul(c0, ph),
                        2 => cmul(c1, ph),
                        _ => cmul(c0, c1),
                    };
                    let (br, bi) = cmul(amps[0], ratio);
                    let err = ((ar - br).powi(2) + (ai - bi).powi(2)).sqrt() / ref_norm;
                    assert!(
                        err < 1e-12,
                        "nontrivial_last={nontrivial_last} angle={theta}: err={err:.3e} d={d} rec={r:?}"
                    );
                }
            }
        }

        #[test]
        fn compile_rotation_trivial_magic_block() {
            replay_two_block(false, small_angle::T_ANGLE);
            replay_two_block(false, -small_angle::T_ANGLE);
            replay_two_block(true, small_angle::T_ANGLE);
        }
    }
}
