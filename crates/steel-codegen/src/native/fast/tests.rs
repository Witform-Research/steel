use super::*;
use steel_span::FileId;

fn program(src: &str) -> MirProgram {
    named_program(src).0
}

fn named_program(src: &str) -> (MirProgram, Interner) {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(src, FileId(0), &mut names).unwrap();
    let hir = steel_hir::lower(&ast, &names).unwrap();
    let typed = steel_types::check(hir, &names).unwrap();
    let mut mir = steel_mir::lower(&typed).unwrap();
    steel_mir::simplify(&mut mir);
    steel_mir::verify(&mir).unwrap();
    (mir, names)
}

fn by_name<'a>(p: &'a MirProgram, names: &Interner, name: &str) -> &'a MirFunction {
    p.functions
        .iter()
        .find(|f| names.resolve(f.name) == Some(name))
        .unwrap()
}
#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn shared_affine_values_lower_to_wrapping_address_arithmetic() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M};
    let (p, names) = named_program(include_str!("../../../../../examples/scalars.stl"));
    let ops = |name: &str| {
        let f = by_name(&p, &names, name);
        let code = analyze(f).unwrap().leaf(false, f.span).unwrap().unwrap();
        Decoder::new(64, &code, DecoderOptions::NONE)
            .into_iter()
            .map(|i| i.mnemonic())
            .collect::<Vec<_>>()
    };
    for name in ["stride", "shared"] {
        assert_eq!(ops(name), [M::Lea, M::Ret]);
    }
    assert_eq!(
        ops("rank"),
        [M::Lea, M::Sub, M::Lea, M::Cmovge, M::Sub, M::Ret]
    );
    assert_eq!(ops("wrap_scale"), [M::Mov, M::Ret]);
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn inlined_arithmetic_and_extrema_keep_wrapping_values_in_registers() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M};
    let mut p = program(concat!(
        include_str!("../../../../../examples/small.stl"),
        "
        fn low(x:i32,y:i32,u:i32,v:i32)->i32{smaller(add(x,y),add(u,v))}
        fn cap(x:i32,y:i32,z:i32)->i32{smaller(score(x,y),z)}
        fn keep(x:i32,y:i32)->i32{smaller(score(x,y),x)}
        fn ordered(x:i32,y:i32)->i32{
            let lo=smaller(x,y);let hi=if y<=x{x}else{y};add(lo,hi)
        }
        fn same_term(x:i32,y:i32,z:i32)->i32{smaller(x+z,y+z)}
        fn reverse_cap(x:i32,y:i32,z:i32)->i32{smaller(z,score(x,y))}
        fn double_score(x:i32,y:i32)->i32{let t=score(x,y);add(t,t)}
        fn reverse_add(x:i32,y:i32,z:i32)->i32{add(z,score(x,y))}"
    ));
    steel_mir::inline_small_calls(&mut p).unwrap();
    let ops = |i: usize| {
        let f = &p.functions[i];
        let code = analyze(f).unwrap().leaf(false, f.span).unwrap().unwrap();
        Decoder::new(64, &code, DecoderOptions::NONE)
            .into_iter()
            .map(|i| i.mnemonic())
            .collect::<Vec<_>>()
    };
    let min_of_sums = [M::Lea, M::Lea, M::Cmp, M::Cmovg, M::Ret];
    assert_eq!(ops(3), min_of_sums);
    assert_eq!(
        ops(4),
        [
            M::Lea,
            M::Sub,
            M::Lea,
            M::Cmovge,
            M::Sub,
            M::Cmp,
            M::Cmovg,
            M::Ret
        ]
    );
    // x must survive the inner selection when it also supplies the cap.
    assert_eq!(ops(5).iter().filter(|&&op| op == M::Cmp).count(), 2);
    assert_eq!(ops(6), [M::Lea, M::Ret]);
    assert_eq!(ops(7), min_of_sums);
    assert_eq!(ops(8), ops(4));
    for i in [9, 10] {
        assert_eq!(
            ops(i),
            [M::Lea, M::Sub, M::Lea, M::Cmovge, M::Sub, M::Add, M::Ret]
        );
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn dot_window_loads_one_new_vector_per_product_after_the_length_guard() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M, Register};
    let p = program(include_str!("../../../../../examples/simd.stl"));
    let f = &p.functions[1];
    let code = analyze(f).unwrap().leaf(true, f.span).unwrap().unwrap();
    // The lane mask table follows the three window loops.
    let ins: Vec<_> = Decoder::new(64, &code[..code.len() - 32], DecoderOptions::NONE)
        .into_iter()
        .collect();
    let guard = ins.iter().find(|op| op.mnemonic() == M::Ja).unwrap();
    assert!(
        ins.iter()
            .any(|op| op.ip() == guard.near_branch_target() && op.mnemonic() == M::Ud2)
    );
    let threshold = ins
        .windows(2)
        .find(|ops| {
            ops[0].mnemonic() == M::Cmp
                && ops[0].op0_register() == Register::R10
                && ops[1].mnemonic() == M::Jb
        })
        .unwrap();
    assert!(guard.ip() < threshold[0].ip());
    assert_eq!(threshold[0].immediate8to64(), 8);

    let mut count = 0;
    for branch in ins
        .iter()
        .skip_while(|op| op.ip() <= guard.near_branch_target())
        .filter(|op| matches!(op.mnemonic(), M::Jne | M::Ja) && op.near_branch_target() < op.ip())
    {
        let start = branch.near_branch_target();
        assert!(start > threshold[1].near_branch_target());
        let body: Vec<_> = ins
            .iter()
            .filter(|op| (start..branch.ip()).contains(&op.ip()))
            .collect();
        let loads: Vec<_> = body
            .iter()
            .filter(|op| op.memory_base() != Register::None)
            .collect();
        let vectors = if count == 0 { 16 } else { 8 };
        assert_eq!(loads.len(), vectors);
        if count == 0 {
            assert_eq!(branch.mnemonic(), M::Ja);
            let odd = ins.iter().find(|op| op.next_ip() == start).unwrap();
            assert_eq!(odd.mnemonic(), M::Jne);
            assert_eq!(odd.near_branch_target(), loads[8].ip());
        }
        for (j, op) in loads.iter().enumerate() {
            assert_eq!(op.mnemonic(), M::Vmovdqu);
            assert_eq!(op.memory_index(), Register::None);
            assert_eq!(op.memory_displacement64() as i64, 32 * (j % 8) as i64 - 128);
        }
        assert_eq!(
            body.iter().filter(|op| op.mnemonic() == M::Vpmulld).count(),
            vectors
        );
        count += 1;
    }
    assert_eq!(count, 3);
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn paired_dot_batches_stay_within_both_streams() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M, Register};
    let p = program(include_str!("../../../../../examples/simd.stl"));
    let f = &p.functions[1];
    let code = analyze(f).unwrap().leaf(true, f.span).unwrap().unwrap();
    let ins: Vec<_> = Decoder::new(64, &code, DecoderOptions::NONE)
        .into_iter()
        .take_while(|i| i.mnemonic() != M::Ret)
        .collect();
    let end = ins
        .iter()
        .position(|i| i.mnemonic() == M::Ja && i.near_branch_target() < i.ip())
        .unwrap();
    let start = ins
        .iter()
        .position(|i| i.ip() == ins[end].near_branch_target())
        .unwrap();
    let odd = &ins[start - 1];
    assert_eq!(odd.mnemonic(), M::Jne);
    let half = ins
        .iter()
        .position(|i| i.ip() == odd.near_branch_target())
        .unwrap();
    for batch in [&ins[start..half], &ins[half..end - 1]] {
        let mut cursors = vec![];
        for op in [M::Vmovdqu, M::Vpmulld] {
            let loads: Vec<_> = batch.iter().filter(|i| i.mnemonic() == op).collect();
            assert_eq!(loads.len(), 8);
            let cursor = loads[0].memory_base();
            cursors.push(cursor);
            for (k, i) in loads.iter().enumerate() {
                assert_eq!(i.memory_base(), cursor);
                assert_eq!(i.memory_index(), Register::None);
                assert_eq!(i.memory_displacement64() as i64, 32 * k as i64 - 128);
            }
            let advances: Vec<_> = batch
                .iter()
                .filter(|i| i.mnemonic() == M::Add && i.op0_register() == cursor)
                .collect();
            assert_eq!(advances.len(), 1);
            assert_eq!(advances[0].immediate32(), 256);
        }
        assert_ne!(cursors[0], cursors[1]);
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn leaf_templates_use_volatile_registers_and_check_the_second_slice_first() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, Register};
    let src = format!(
        "{} {}",
        include_str!("../../../../../examples/simd.stl"),
        include_str!("../../../../../examples/small.stl")
    );
    let p = program(&src);
    assert_eq!(p.functions.len(), 6);
    for (i, f) in p.functions.iter().enumerate() {
        let plan = analyze(f).unwrap();
        let generic = plan.leaf(false, f.span).unwrap();
        let code = plan.leaf(true, f.span).unwrap().unwrap();
        let mut decoder = Decoder::new(64, &code, DecoderOptions::NONE);
        let mut ops = vec![];
        let mut wide = false;
        while decoder.can_decode() {
            let inst = decoder.decode();
            assert!(!inst.is_invalid());
            assert_ne!(inst.memory_base(), Register::RSP);
            assert!(!matches!(
                inst.mnemonic(),
                Mnemonic::Push | Mnemonic::Pop | Mnemonic::Call
            ));
            for k in 0..inst.op_count() {
                let reg = inst.op_register(k);
                if (Register::YMM0..=Register::YMM15).contains(&reg) {
                    assert!(reg <= Register::YMM5);
                    wide = true;
                }
            }
            ops.push(inst.mnemonic());
            if inst.mnemonic() == Mnemonic::Ret {
                break;
            }
        }
        assert_eq!(ops.last(), Some(&Mnemonic::Ret));
        assert_eq!(wide, i < 3);
        if i < 3 {
            assert!(generic.is_none());
            assert!(ops.contains(&Mnemonic::Vzeroupper));
            assert!(ops.contains(&[Mnemonic::Vpaddd, Mnemonic::Vpmulld, Mnemonic::Vpmaxsd][i]));
        } else {
            assert_eq!(generic, Some(code.clone()));
            assert!(ops.len() <= 10);
        }
        if i == 1 {
            let guard = ops.iter().position(|op| *op == Mnemonic::Ja).unwrap();
            let load = ops.iter().position(|op| *op == Mnemonic::Vmovdqu).unwrap();
            assert!(guard < load);
            assert_eq!(decoder.decode().mnemonic(), Mnemonic::Ud2);
        }
    }
}

#[test]
fn inlining_exposes_vector_expressions_and_preserves_bounds() {
    let mut p = program(include_str!("../../../../../examples/kernels.stl"));
    assert!(analyze(&p.functions[2]).is_none());
    assert!(analyze(&p.functions[4]).is_none());
    assert_eq!(steel_mir::inline_small_calls(&mut p).unwrap(), 3);
    for i in [2, 4, 5] {
        let f = &p.functions[i];
        let plan = analyze(f).unwrap();
        assert!(matches!(plan.action, Action::Vector { .. }));
        assert!(
            f.blocks
                .iter()
                .flat_map(|b| &b.instructions)
                .all(|i| !matches!(i, Instruction::Call { .. }))
        );
        #[cfg(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            any(windows, target_os = "linux")
        ))]
        {
            use iced_x86::{Decoder, DecoderOptions, Mnemonic};
            let code = plan.leaf(true, f.span).unwrap().unwrap();
            let instructions = Decoder::new(64, &code, DecoderOptions::NONE)
                .into_iter()
                .map(|inst| inst.mnemonic())
                .collect::<Vec<_>>();
            assert!(instructions.contains(&if i == 4 {
                Mnemonic::Vpblendvb
            } else {
                Mnemonic::Vpmulld
            }));
            assert!(!instructions.contains(&Mnemonic::Call));
            assert!(instructions.contains(&Mnemonic::Vzeroupper));
        }
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn exhausted_avx_registers_and_conditional_loads_keep_the_fallback() {
    let mut p = program(
        "fn large(a:&[i32])->i32{
          let mut i:usize=0;let mut x=0;
          while i<a.len(){let v=a[i];x=x+((v+1)*(v+2)+(v+3)*(v+4));i=i+1;}x}
        fn get(a:&[i32])->i32{a[0]}
        fn use_if(x:i32,a:&[i32])->i32{if x>0{get(a)}else{x}}",
    );
    assert_eq!(steel_mir::inline_small_calls(&mut p).unwrap(), 0);
    let plan = analyze(&p.functions[0]).unwrap();
    assert!(matches!(plan.action, Action::Vector { .. }));
    assert!(plan.leaf(true, p.functions[0].span).unwrap().is_none());
    assert!(analyze(&p.functions[2]).is_none());
}

#[test]
fn recurrence_windows_match_binary_composition() {
    for factor in [0i32, 1, -1, 2, 6, 81, 625, i32::MIN, i32::MAX] {
        for (bits, table) in [
            (4, emit::coefficients(factor)),
            (5, emit::digit_table::<5>(factor)),
        ] {
            let rows = table.chunks_exact(8 << bits);
            assert!(rows.len() <= 64usize.div_ceil(bits) && rows.remainder().is_empty());
            for count in (0..=260u64).chain([0x1234_5678_dead_beef, 1 << 32, 1 << 63, u64::MAX]) {
                let (mut expected, mut shift) = (19i32, -37i32);
                let (mut m, mut q) = (factor, count);
                while q > 0 {
                    if q & 1 != 0 {
                        expected = expected.wrapping_mul(m).wrapping_add(shift);
                    }
                    shift = shift.wrapping_mul(m).wrapping_add(shift);
                    m = m.wrapping_mul(m);
                    q >>= 1;
                }
                let mut actual = 19i32;
                for (row, data) in rows.clone().enumerate() {
                    let j = ((count >> (bits * row)) & ((1 << bits) - 1)) as usize * 8;
                    let m = i32::from_le_bytes(data[j..j + 4].try_into().unwrap());
                    let b = i32::from_le_bytes(data[j + 4..j + 8].try_into().unwrap());
                    actual = actual.wrapping_mul(m).wrapping_add(b.wrapping_mul(-37));
                }
                assert_eq!(
                    actual, expected,
                    "factor={factor} count={count} bits={bits}"
                );
            }
        }
    }
}

#[test]
fn selects_checked_unit_stride_slices() {
    let p = program(include_str!("../../../../../examples/simd.stl"));
    for (f, inputs) in p.functions.iter().zip([1, 2, 1]) {
        let plan = analyze(f).unwrap();
        assert!(matches!(plan.action, Action::Vector { .. }));
        assert_eq!(plan.checked.len(), inputs);
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn lowered_ir_has_checked_vector_loads_and_scalar_selects() {
    let src = format!(
        "{} fn smaller(x:i32,y:i32)->i32{{if x<y{{x}}else{{y}}}}",
        include_str!("../../../../../examples/simd.stl")
    );
    let p = program(&src);
    let plans = plans(&p);
    let triple = Triple::host();
    let width = triple.pointer_width().unwrap();
    let isa = cranelift_codegen::isa::lookup(triple)
        .unwrap()
        .finish(settings::Flags::new(settings::builder()))
        .unwrap();
    let mut module =
        ObjectModule::new(ObjectBuilder::new(isa, "vector_test", default_libcall_names()).unwrap());
    for (i, f) in p.functions.iter().enumerate() {
        let mut cx = module.make_context();
        let mut sig = module.make_signature();
        for id in &f.parameters {
            let ty = native_type(f.values[id.0 as usize], width).unwrap();
            sig.params.push(AbiParam::new(ty));
        }
        sig.returns.push(AbiParam::new(types::I32));
        cx.func.signature = sig;
        plans[&f.def_id]
            .emit(
                &mut cx,
                &mut FunctionBuilderContext::new(),
                &mut module,
                f.span,
            )
            .unwrap();
        cranelift_codegen::verify_function(&cx.func, module.isa()).unwrap();
        let ir = cx.func.display().to_string();
        if i == 3 {
            assert!(ir.contains("select ") && !ir.contains("brif "), "{ir}");
        } else {
            let first = ir.find("load.i32x4").unwrap();
            assert!(ir.contains("shuffle ") && ir.contains("load.i32 "), "{ir}");
            if i == 1 {
                assert!(ir.find("trapnz ").unwrap() < first, "{ir}");
            }
        }
    }
}

#[test]
fn distinguishes_total_diamonds_and_loop_carried_state() {
    let p = program(
        "fn min(a:i32,b:i32)->i32{if a<b{a}else{b}}
      fn f(n:usize, seed:i32)->i32{
        let a=[5,seed,11];let mut x=0;let mut i:usize=0;
        while i<n {if x<seed {x=x+a[i%3];}else{x=x-a[i%3];}i=i+1;}x}
      fn g(n:usize)->i32{
        let a=[2,3];let mut x=3;let mut i:usize=0;
        while i<n{x=6*x-a[i%2];i=i+1;}x}",
    );
    assert!(matches!(
        analyze(&p.functions[0]).unwrap().action,
        Action::Scalar(_)
    ));
    assert!(matches!(
        analyze(&p.functions[1]).unwrap().action,
        Action::Stateful(_)
    ));
    assert!(matches!(
        analyze(&p.functions[2]).unwrap().action,
        Action::Periodic {
            multiplier: 6,
            subtract: true,
            ..
        }
    ));
}

#[test]
fn prefix_coefficients_require_a_single_quadratic_input() {
    let p = program(
        "fn first(n:usize,s:i32)->i32{
        let a=[s,2,s-1];let mut x=33;let mut i:usize=0;
        while i<n {x=x*7-a[i%3]*s;i=i+1;}x}
        fn cubic(n:usize,s:i32)->i32{
        let a=[s,1];let mut x=0;let mut i:usize=0;
        while i<n {x=x+a[i%2]*s*s;i=i+1;}x}
        fn several(n:usize,a:i32,b:i32)->i32{
        let v=[a,b];let mut x=0;let mut i:usize=0;
        while i<n {x=x+v[i%2];i=i+1;}x}",
    );
    for (index, f) in p.functions.iter().enumerate() {
        let plan = analyze(f).unwrap();
        let Action::Periodic {
            term,
            subtract,
            multiplier,
        } = plan.action
        else {
            unreachable!()
        };
        let prefixes = prefix::Prefixes::build(&plan, term, subtract, multiplier);
        if index == 0 {
            let p = prefixes.unwrap();
            assert_eq!(p.rows, [[0; 3], [0, 0, -1], [0, -2, -7]]);
            assert_eq!(p.full, [0, -13, -50]);
        } else {
            assert!(prefixes.is_none());
        }
    }
}

#[test]
fn preserves_conditional_traps_and_observable_effects() {
    for src in [
        "fn f(a:i32,b:i32)->i32{if a<b {a/b}else{a}}",
        "fn f(a:i32,b:i32)->i32{if a<b {a%b}else{a}}",
        "fn f(a:&[i32],b:i32)->i32{if b<0 {a[0]}else{b}}",
        "fn f(a:i32,b:i32)->i32{if a<b {g(b)}else{a}} fn g(x:i32)->i32{x}",
        "fn f(a:&[i32],b:&[i32])->i32{let mut i:usize=0;let mut x=0;
            while i<a.len(){if a[i]>0 {x=x+b[i];}i=i+1;} x}",
        "fn f(a:&[i32])->i32{let mut i:usize=0;let mut x=0;
            while i<a.len(){x=x+a[i+1];i=i+1;} x}",
        "fn f(a:&[i32])->i32{let mut i:usize=0;let mut x=0;
            while i<a.len(){x=x+a[i];i=i+2;} x}",
        "fn f(a:&[i32],out:&mut i32)->i32{let mut i:usize=0;let mut x=0;
            while i<a.len(){x=x+a[i];*out=x;i=i+1;} x}",
        "fn f(a:&[i32])->i32{let mut i:usize=0;let mut x=0;
            while i<a.len(){x=x*a[i]+1;i=i+1;} x}",
        "fn f(n:usize)->i32{let mut a=[1,3];let mut x=0;let mut i:usize=0;
            while i<n{x=x+a[i%2];a[0]=x;i=i+1;}x}",
    ] {
        assert!(analyze(&program(src).functions[0]).is_none(), "{src}");
    }
}

#[test]
fn multi_stream_domains_remap_guards_and_share_work() {
    let src = include_str!("../../../../../examples/streams.stl");
    let (p, names) = named_program(&format!(
        "{src}
        fn alias(a:&[i32])->i32{{cross(a,a)}}
        fn remap(a:&[i32],b:&[i32])->i32{{weighted(b,a)}}
        fn dead(a:&[i32],b:&[i32])->i32{{let unused=cross(a,b);energy(a)}}
        fn diff(a:&[i32],b:&[i32],n:usize)->i32{{prefix(a,b,n)-prefix(b,a,n)}}
        fn independent(a:&[i32],b:&[i32],n:usize)->i32{{prefix(a,b,n)+cross(a,b)}}
        fn unequal(a:&[i32],b:&[i32])->i32{{prefix(a,b,8)+prefix(b,a,16)}}
        fn conditional(a:&[i32],b:&[i32],x:i32)->i32{{if x>0{{cross(a,b)}}else{{energy(a)}}}}
        fn dependent(a:&[i32],b:&[i32])->i32{{cross(a,b)*energy(a)}}"
    ));
    let plans = fusion::module_plans(&p);
    let plan = |name: &str| &plans[&by_name(&p, &names, name).def_id];
    for name in ["independent", "unequal", "conditional", "dependent"] {
        assert!(
            !plans.contains_key(&by_name(&p, &names, name).def_id),
            "{name}"
        );
    }
    assert_eq!(plan("prefix").limit, Some(Limit::Arg(2)));
    for name in [
        "pipeline",
        "features",
        "cross",
        "weighted",
        "cancelled",
        "stages",
        "dead",
    ] {
        let p = plan(name);
        assert_eq!(p.limit, Some(Limit::Len(0)));
        assert_eq!(p.checked, [0, 1]);
    }
    let dead = plan("dead");
    let Action::Vector { term, .. } = dead.action else {
        unreachable!()
    };
    assert_eq!(dead.data_inputs(term).collect::<Vec<_>>(), [0]);
    assert!(matches!(
        plan("weighted").action,
        Action::Vector { weight: 5, .. }
    ));
    let cancelled = plan("cancelled");
    assert!(matches!(cancelled.action, Action::Vector { weight: 0, .. }));
    assert_eq!(
        cancelled.nodes[cancelled.initial.unwrap()],
        Node::Const(-24)
    );
    assert_eq!(plan("alias").checked, [0]);
    assert_eq!(plan("remap").limit, Some(Limit::Len(1)));
    assert_eq!(plan("remap").checked, [1, 0]);
    assert_eq!(plan("diff").limit, Some(Limit::Arg(2)));
    assert!(matches!(
        plan("diff").action,
        Action::Vector { weight: 0, .. }
    ));
    // A second index or a changed accumulator must invalidate the
    // proof even when the final expression would cancel it.
    for bad in [
        src.replace("k < a.len()", "k < b.len()"),
        src.replace("z + a[k] * b[k]", "z + x * b[k]"),
        src.replace("k = k + 1", "k = k + 2"),
        src.replace("b[j] * a[j]", "b[j+1] * a[j]"),
    ] {
        let (changed, names) = named_program(&bad);
        assert!(
            !fusion::module_plans(&changed)
                .contains_key(&by_name(&changed, &names, "stages").def_id)
        );
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn fused_stream_kernels_remove_calls_and_keep_the_guard_on_zero_weight() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M, Register};
    let (p, names) = named_program(include_str!("../../../../../examples/streams.stl"));
    let plans = fusion::module_plans(&p);
    let decoded = |name: &str| {
        let f = by_name(&p, &names, name);
        let code = plans[&f.def_id].leaf(true, f.span).unwrap().unwrap();
        Decoder::new(64, &code, DecoderOptions::NONE)
            .into_iter()
            .take_while(|inst| inst.mnemonic() != M::Ret)
            .collect::<Vec<_>>()
    };
    let ops = |name: &str| {
        decoded(name)
            .iter()
            .map(|inst| inst.mnemonic())
            .collect::<Vec<_>>()
    };
    assert_eq!(ops("cancelled"), [M::Mov, M::Cmp, M::Ja, M::Mov]);
    for i in ["pipeline", "features", "stages"] {
        let ins = ops(i);
        assert!(!ins.contains(&M::Call));
        assert!(ins.contains(&M::Vpandn));
        let start = ins.iter().position(|&m| m == M::Vmovdqu).unwrap();
        assert!(ins.iter().position(|&m| m == M::Ja).unwrap() < start);
        let code = decoded(i);
        let batch = &code[start..ins.iter().position(|&m| m == M::Jb).unwrap()];
        assert_eq!(
            batch
                .iter()
                .filter(|op| op.mnemonic() == M::Vpmulld)
                .count(),
            8
        );
        let loads: Vec<_> = batch
            .iter()
            .filter(|op| op.memory_index() == Register::R9)
            .collect();
        assert_eq!(loads.len(), 16);
        let second = if i == "features" {
            M::Vpaddd
        } else {
            M::Vmovdqu
        };
        for (index, pair) in loads.as_chunks::<2>().0.iter().enumerate() {
            assert_ne!(pair[0].memory_base(), pair[1].memory_base());
            assert_eq!(pair[0].mnemonic(), M::Vmovdqu);
            assert_eq!(pair[1].mnemonic(), second);
            for op in pair {
                assert_eq!(op.memory_index_scale(), 4);
                assert_eq!(op.memory_displacement64() as i64, index as i64 * 32 - 128);
            }
        }
    }
    assert!(ops("minimum").contains(&M::Vpminsd));
    assert!(ops("maximum").contains(&M::Vpmaxsd));
    assert!(
        !ops("envelope")
            .iter()
            .any(|m| matches!(m, M::Vpblendvb | M::Vpminsd | M::Vpmaxsd))
    );
}

#[test]
fn module_summaries_fuse_adjacent_and_nested_reductions() {
    let p = program(include_str!("../../../../../examples/fusion.stl"));
    let plans = fusion::module_plans(&p);
    assert_eq!(plans.len(), 8);
    let nested = &plans[&p.functions[1].def_id];
    assert!(matches!(nested.action, Action::Vector {term,..}
        if matches!(nested.nodes[term],Node::Binary(Op::Multiply,x,y) if x==y)));
    for (function, init) in p.functions.iter().zip([10, 7, 3, 7, 10]) {
        let plan = &plans[&function.def_id];
        assert_eq!(plan.checked, [0]);
        assert_eq!(plan.limit, Some(Limit::Len(0)));
        assert_eq!(plan.nodes[plan.initial.unwrap()], Node::Const(init));
        assert!(matches!(plan.action, Action::Vector { .. }));
        assert_eq!(
            plan.nodes.iter().filter(|n| **n == Node::Read(0)).count(),
            1
        );
    }
}

#[test]
fn fusion_rejects_cross_iteration_state_traps_recursion_and_distinct_domains() {
    let src = include_str!("../../../../../examples/fusion.stl");
    for changed in [
        src.replace("y + v * v", "y + v * x"),
        src.replace("y + v * v", "y * 2 + v"),
        src.replace("y + v * v", "y + 9 / v"),
        src.replace("j = j + 1", "j = j + 2"),
        src.replace("j < a.len()", "j < 32"),
        src.replace("let mut j: usize = 0", "let mut j: usize = 1"),
    ] {
        let p = program(&changed);
        assert!(!fusion::module_plans(&p).contains_key(&p.functions[4].def_id));
    }
    let p = program(&format!(
        "{src}
        fn different(a:&[i32], b:&[i32])->i32{{total(a)+squared(b)}}
        fn recurse(a:&[i32])->i32{{total(a)+recurse(a)}}
        fn trap(a:&[i32])->i32{{let d=2/total(a); squared(a)}}
        fn nonlinear(a:&[i32])->i32{{total(a)*squared(a)}}
        fn second(a:&[i32], b:&[i32])->i32{{total(b)+squared(b)}}"
    ));
    let plans = fusion::module_plans(&p);
    assert_eq!(plans.len(), 9);
    assert_eq!(plans[&p.functions.last().unwrap().def_id].checked, [1]);
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn profile_guard_checks_the_full_length_after_all_slice_guards() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, Register};
    let p = program(include_str!("../../../../../examples/simd.stl"));
    let dot = &p.functions[1];
    let mut plan = analyze(dot).unwrap();
    let ordinary = plan.leaf(true, dot.span).unwrap().unwrap();
    plan.specialize(Some(31));
    assert_eq!(ordinary, plan.leaf(true, dot.span).unwrap().unwrap());
    plan.specialize(Some(32));
    let guided = plan.leaf(true, dot.span).unwrap().unwrap();
    assert_ne!(ordinary, guided);
    let code: Vec<_> = Decoder::new(64, &guided, DecoderOptions::NONE)
        .into_iter()
        .take_while(|i| i.mnemonic() != Mnemonic::Ret)
        .collect();
    let bounds = code
        .iter()
        .position(|i| i.mnemonic() == Mnemonic::Ja)
        .unwrap();
    let guard = code
        .iter()
        .position(|i| {
            i.mnemonic() == Mnemonic::Cmp
                && i.op0_register() == Register::R8
                && i.immediate32() == 32
        })
        .unwrap();
    let first = code
        .iter()
        .position(|i| i.mnemonic() == Mnemonic::Vmovdqu)
        .unwrap();
    assert!(bounds < guard && guard < first);
    assert_eq!(code[guard + 1].mnemonic(), Mnemonic::Jne);
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn native_select_and_cycle_reuse_flags_without_a_branch() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M};
    let p = program(
        "fn choose(x:i32,y:i32)->i32{if x<y{x*3+y}else{x-y*2}}
        fn shifted(seed:i32,n:usize)->i32{
            let a=[seed,seed+1,seed-1,seed+2];
            let mut i:usize=0;let mut s=0;
            while i<n{s=s+a[i%4];i=i+1;}s
        }
        fn same(x:i32)->i32{if x<x{x*3+x}else{x-x*2}}
        fn nested(x:i32,y:i32)->i32{(if x<y{x*3+y}else{x-y*2})+x}
        fn factored(x:i32,y:i32)->i32{if x<y{x*9+y*63}else{x-y*2}}
        fn other(x:i32,y:i32)->i32{if x<y{x*9+y*62}else{x-y*2}}",
    );
    let ops = |i: usize| {
        let f = &p.functions[i];
        let plan = analyze(f).unwrap();
        let code = plan.leaf(false, f.span).unwrap().unwrap();
        Decoder::new(64, &code, DecoderOptions::NONE)
            .into_iter()
            .map(|i| i.mnemonic())
            .collect::<Vec<_>>()
    };
    assert_eq!(ops(0), [M::Lea, M::Sub, M::Lea, M::Cmovge, M::Sub, M::Ret]);
    assert_eq!(ops(4), [M::Lea, M::Lea, M::Sub, M::Cmovge, M::Sub, M::Ret]);
    assert!(ops(5).contains(&M::Imul));
    assert_eq!(
        ops(1),
        [M::Lea, M::Imul, M::Shr, M::And, M::Cmp, M::Adc, M::Ret]
    );
    // An aliased argument or a still-live argument requires the
    // non-destructive expression path.
    for i in [2, 3] {
        assert!(ops(i).contains(&M::Cmp));
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn affine_selections_share_only_proven_comparisons() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M};
    let (mut p, names) = named_program(concat!(
        include_str!("../../../../../examples/small.stl"),
        "
        fn credit(x:i32,y:i32)->i32{add(score(x,y),smaller(x,y))}
        fn flipped(x:i32,y:i32)->i32{add(smaller(y,x),score(x,y))}
        fn recover(x:i32,y:i32)->i32{add(score(x,y),y)}
        fn repeated(x:i32,y:i32)->i32{add(smaller(x,y),smaller(y,x))}
        fn product(x:i32,y:i32)->i32{smaller(x,y)*(if y>=x{y}else{x})}
        fn unrelated(x:i32,y:i32,z:i32)->i32{add(score(x,y),smaller(x,z))}
        fn unordered(x:i32,y:i32)->i32{add(if x==y{x*3+y}else{x-y*2},smaller(x,y))}"
    ));
    steel_mir::inline_small_calls(&mut p).unwrap();
    let ops = |name: &str| {
        let f = by_name(&p, &names, name);
        let code = analyze(f).unwrap().leaf(false, f.span).unwrap().unwrap();
        Decoder::new(64, &code, DecoderOptions::NONE)
            .into_iter()
            .map(|i| i.mnemonic())
            .collect::<Vec<_>>()
    };
    assert_eq!(ops("add"), [M::Lea, M::Ret]);
    assert_eq!(ops("smaller"), [M::Cmp, M::Mov, M::Cmovl, M::Ret]);
    assert_eq!(ops("credit"), [M::Lea, M::Sub, M::Cmovge, M::Ret]);
    assert_eq!(ops("flipped"), ops("credit"));
    assert_eq!(ops("recover"), [M::Lea, M::Sub, M::Lea, M::Cmovge, M::Ret]);
    assert_eq!(ops("repeated"), [M::Cmp, M::Mov, M::Cmovl, M::Add, M::Ret]);
    assert_eq!(ops("product"), [M::Mov, M::Imul, M::Ret]);
    for name in ["unrelated", "unordered"] {
        assert_eq!(ops(name).iter().filter(|&&op| op == M::Cmp).count(), 2);
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn paired_sum_batches_touch_exactly_their_eight_vectors() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M, Register};
    let p = program(include_str!("../../../../../examples/simd.stl"));
    let f = &p.functions[0];
    let code = analyze(f).unwrap().leaf(true, f.span).unwrap().unwrap();
    let ins: Vec<_> = Decoder::new(64, &code, DecoderOptions::NONE)
        .into_iter()
        .take_while(|i| i.mnemonic() != M::Ret)
        .collect();
    let end = ins.iter().position(|i| i.mnemonic() == M::Ja).unwrap();
    let start = ins
        .iter()
        .position(|i| i.ip() == ins[end].near_branch_target())
        .unwrap();
    assert_eq!(ins[start - 1].mnemonic(), M::Jne);
    assert_eq!(ins[start - 1].near_branch_target(), ins[start + 9].ip());
    for block in [start, start + 9] {
        for j in 0..8 {
            let load = &ins[block + j];
            assert_eq!(load.mnemonic(), M::Vpaddd);
            assert_eq!(load.memory_index(), Register::None);
            assert_eq!(load.memory_displacement64() as i64, 32 * j as i64 - 128);
        }
        let advance = &ins[block + 8];
        assert_eq!(advance.mnemonic(), M::Add);
        assert_eq!(advance.immediate32(), 256);
    }
    assert_eq!(ins[end - 1].mnemonic(), M::Sub);
    assert_eq!(ins[end - 1].immediate8(), 2);
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn paired_and_biased_sums_mask_only_the_last_checked_vector() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M, Register};
    let p = program(
        "
        fn delta(a:&[i32],b:&[i32])->i32{
            let mut i:usize=0; let mut s=9;
            while i<a.len(){s=s+(a[i]-b[i]);i=i+1;} s
        }
        fn biased(a:&[i32],b:&[i32],k:i32)->i32{
            let mut i:usize=0; let mut s=k;
            while i<a.len(){s=s+(a[i]*b[i]+k);i=i+1;} s
        }",
    );
    for f in &p.functions {
        let code = analyze(f).unwrap().leaf(true, f.span).unwrap().unwrap();
        let ins: Vec<_> = Decoder::new(64, &code, DecoderOptions::NONE)
            .into_iter()
            .take_while(|i| i.mnemonic() != M::Ret)
            .collect();
        let mask = ins.iter().position(|i| i.mnemonic() == M::Vpandn).unwrap();
        let guard = ins.iter().position(|i| i.mnemonic() == M::Ja).unwrap();
        if f.parameters.len() == 2 {
            let reads: Vec<_> = ins[..mask]
                .iter()
                .filter(|i| i.memory_index() == Register::R8)
                .collect();
            assert_eq!(reads.len(), 2);
            assert_eq!(reads[0].mnemonic(), M::Vpaddd);
            assert_eq!(reads[1].mnemonic(), M::Vpsubd);
            for load in reads {
                assert_eq!(load.memory_index_scale(), 4);
                assert_eq!(load.memory_displacement64() as i64, -32);
            }
        } else {
            let end = ins[..mask]
                .iter()
                .position(|i| {
                    i.mnemonic() == M::Lea
                        && i.op0_register() == Register::R9
                        && i.memory_base() == Register::R8
                        && i.memory_displacement64() as i64 == -8
                })
                .unwrap();
            assert!(guard < end);
            let suffix = &ins[end + 1..mask];
            assert_eq!(suffix[0].mnemonic(), M::Vmovdqu);
            assert_eq!(suffix[1].mnemonic(), M::Vpmulld);
            for load in &suffix[..2] {
                assert_eq!(load.memory_index(), Register::R9);
                assert_eq!(load.memory_index_scale(), 4);
                assert_eq!(load.memory_displacement64(), 0);
            }
            assert_eq!(suffix[2].mnemonic(), M::Vpaddd);
        }
    }
}

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(windows, target_os = "linux")
))]
#[test]
fn vector_tail_loads_end_exactly_at_the_checked_limit() {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic as M, Register};
    let p = program(include_str!("../../../../../examples/simd.stl"));
    for f in &p.functions {
        let code = analyze(f).unwrap().leaf(true, f.span).unwrap().unwrap();
        let ins: Vec<_> = Decoder::new(64, &code, DecoderOptions::NONE)
            .into_iter()
            .take_while(|i| i.mnemonic() != M::Ret)
            .collect();
        // In each stream the final 32-byte operand must start at
        // cursor + 4 * remaining - 32, even for a one-element tail.
        let mask = ins.iter().position(|i| i.mnemonic() == M::Vpandn).unwrap();
        let loads: Vec<_> = ins[..mask]
            .iter()
            .filter(|i| i.memory_index() == Register::R8)
            .collect();
        assert_eq!(loads.len(), f.parameters.len());
        for load in loads {
            assert_eq!(load.memory_index_scale(), 4);
            assert_eq!(load.memory_displacement64() as i64, -32);
        }
    }
}
