use super::*;
use steel_span::FileId;

fn program(src: &str) -> MirProgram {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(src, FileId(0), &mut names).unwrap();
    let hir = steel_hir::lower(&ast, &names).unwrap();
    let typed = steel_types::check(hir, &names).unwrap();
    let mut mir = steel_mir::lower(&typed).unwrap();
    steel_mir::simplify(&mut mir);
    steel_mir::verify(&mir).unwrap();
    mir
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
        let table = emit::coefficients(factor);
        let (rows, remainder) = table.as_chunks::<128>();
        assert!(rows.len() <= 16 && remainder.is_empty());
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
            for (row, data) in rows.iter().enumerate() {
                let j = ((count >> (4 * row)) & 15) as usize * 8;
                let m = i32::from_le_bytes(data[j..j + 4].try_into().unwrap());
                let b = i32::from_le_bytes(data[j + 4..j + 8].try_into().unwrap());
                actual = actual.wrapping_mul(m).wrapping_add(b.wrapping_mul(-37));
            }
            assert_eq!(actual, expected, "factor={factor} count={count}");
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
