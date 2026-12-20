use steel_span::{Diagnostic, FileId, Interner};
use steel_types::{PointerWidth, TypedHir, check_with_pointer_width, layout_of};

fn check(src: &str, width: PointerWidth) -> Result<TypedHir, Vec<Diagnostic>> {
    let mut names = Interner::new();
    let ast = steel_parser::parse_source(src, FileId(0), &mut names)?;
    let hir = steel_hir::lower(&ast, &names)?;
    check_with_pointer_width(hir, &names, width)
}

#[test]
fn enum_array_and_slice_layouts() {
    for width in [PointerWidth::Bits32, PointerWidth::Bits64] {
        let typed=check("enum Flag{No,Yes} struct Rec{ tag:u8, vals:[Option;2] } enum Option{None,Some(i64),Byte(u8)} fn f(a:&[Rec]){}",width).unwrap();
        let flag = &typed.enum_layouts[0];
        assert_eq!((flag.size, flag.align, flag.tag_size), (1, 1, 1));
        let opt = &typed.enum_layouts[1];
        assert_eq!(
            (opt.size, opt.align, opt.tag_size, opt.payload_offset),
            (16, 8, 1, 8)
        );
        assert_eq!(
            (typed.layouts[0].fields[1].offset, typed.layouts[0].size),
            (8, 40)
        );
        let ty = typed.function_signatures[0].parameters[0];
        assert_eq!(
            layout_of(
                ty,
                width,
                &typed.layouts,
                &typed.enum_layouts,
                &typed.arrays
            ),
            Some((2 * width.bytes(), width.bytes()))
        );
    }
    for (n, bytes) in [(256, 1), (257, 4)] {
        let names = (0..n)
            .map(|i| format!("V{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let t = check(&format!("enum Big{{{names}}}"), PointerWidth::Bits32).unwrap();
        assert_eq!(t.enum_layouts[0].tag_size, bytes);
    }
}

#[test]
fn rejects_invalid_patterns_types_borrows_and_authority() {
    for (src, code) in [
        ("enum A{X,Y} fn f(a:A)->i32{match a {A::X=>0}}", "E2025"),
        ("enum A{X} fn f(){A::Y;}", "E1108"),
        ("enum A{X} fn f(){A::X(1);}", "E2009"),
        ("enum A{X(i32)} fn f(a:A){match a{A::X=>{}}}", "E2009"),
        (
            "enum A{X(i32),Y} fn f(a:A)->i32{match a{A::X(n)=>n,A::Y=>n}}",
            "E1102",
        ),
        ("fn f(b:bool)->i32{match b{true=>2,false=>false}}", "E2008"),
        ("fn f(n:i32)->i32{match n {1=>2}}", "E2025"),
        ("fn f(){let a=[1,2]; a[false];}", "E2026"),
        ("fn f(){let a=[1,2]; a[0]=2;}", "E2021"),
        ("fn f(s:&[i32]){s[0]=3;}", "E2021"),
        ("fn f(){let s={let a=[5]; &a[..]};}", "E2024"),
        ("fn f(){let s={&[1,2]};}", "E2024"),
        ("fn f()->&[i32]{let a=[1]; &a}", "E2018"),
        ("enum E{Next([S;2])} struct S{v:E}", "E2019"),
        ("enum E{X(ClockCap)}", "E0402"),
        ("fn f(a:[NetCap;1]){}", "E0402"),
        ("fn f(a:&[FsReadCap]){}", "E0402"),
        ("fn f(io:FsWriteCap){let a=[io];}", "E0402"),
        ("fn f(io:EnvCap){match io {copy=>{}}}", "E0402"),
        ("fn f(x:[i64;4294967295]){}", "E2019"),
        ("fn f(){let x:[i32;2]=[0];}", "E2027"),
        (
            "fn f(){match 1{9999999999999999999999999=>0,_=>1};}",
            "E1002",
        ),
    ] {
        let errors = check(src, PointerWidth::Bits32).unwrap_err();
        assert!(errors.iter().any(|d| d.code == code), "{src} {errors:?}");
    }
}

#[test]
fn arrays_and_matches_are_values() {
    for src in [
        include_str!("../../steel-cli/tests/fixtures/token.stl"),
        include_str!("../../steel-cli/tests/fixtures/slice_sum.stl"),
        "fn f()->i32{let s=&[1,2]; let empty:&[u8]=&[]; s[1]}",
        "fn f(b:bool)->i32 { let mut x=[[1,2],[3,4]]; match b {true=>{x[0][0]=9;} false=>{}} x[0][0] }",
        "enum E{X(i32),Y} fn f(a:E)->i32{match a{E::X(_)=>{return 1;},_=>{return 2;}}}",
        "fn f(a:[i32;4])->i32{let mut i=0;let mut sum=0;while i<4{sum=sum+a[i];i=i+1;} sum}",
    ] {
        check(src, PointerWidth::Bits32).unwrap();
    }
}
