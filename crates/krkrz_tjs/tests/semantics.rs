use krkrz_tjs::{Value, Vm, VmAbort, compile};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    source: String,
    expected: Value,
}

#[test]
fn array_negative_indices_address_the_tail() {
    let source = r#"
        var a=[10,20,30], r=[];
        r.add(a[-1]); r.add(a['-3']); r.add(typeof a[-4]);
        a[-2]=7; a[-1]+=2;
        r.add(a.join(','));
        a.insert(-1,9); a.erase(-2); delete a[-1];
        r.add(a.join(','));
        var caught=0;
        try { a[-3]=1; } catch { caught++; }
        r.add(caught); r.add(typeof [][-1]);
        return r.join('|');
    "#;
    let result = Vm::default()
        .execute(
            &compile("array-tail", source).unwrap(),
            &mut (),
            &mut 10_000,
        )
        .unwrap();
    assert_eq!(
        result,
        Value::string("30|10|undefined|10,7,32|10,7|1|undefined")
    );
}

#[test]
fn dictionary_literal_accepts_one_leading_separator() {
    let source = "var d=%[/*removed option*/,a:7,];return [d.a,typeof %[,].missing].join('|');";
    let result = Vm::default()
        .execute(
            &compile("dictionary-leading-comma", source).unwrap(),
            &mut (),
            &mut 1000,
        )
        .unwrap();
    assert_eq!(result, Value::string("7|undefined"));
    assert!(compile("dictionary-two-commas", "var d=%[,,a:7];").is_err());
}
#[test]
fn original_startup_builtin_corpus() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("fixtures/startup_builtins.json")).unwrap();
    for case in cases {
        let program = compile(&case.name, &case.source).unwrap();
        let value = Vm::default()
            .execute(&program, &mut (), &mut 100_000)
            .unwrap_or_else(|e| panic!("{}: {e:#}", case.name));
        assert_eq!(value, case.expected, "{}", case.name);
    }
}
#[test]
fn community_reference_corpus() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("fixtures/semantics.json")).unwrap();
    for case in cases {
        let program =
            compile(&case.name, &case.source).unwrap_or_else(|e| panic!("{}: {e:#}", case.name));
        let value = Vm::default()
            .execute(&program, &mut (), &mut 10_000)
            .unwrap_or_else(|e| panic!("{}: {e:#}", case.name));
        assert_eq!(value, case.expected, "{}", case.name);
    }
}
#[test]
fn script_catch_cannot_hide_budget_or_missing_native_implementation() {
    for source in [
        "try { while(1) {} } catch { return 42; }",
        "function f(){while(1){}} try { f(); } catch { return 42; }",
        "try { Unknown(); } catch { return 42; }",
    ] {
        let mut vm = Vm::default();
        vm.bind_global(krkrz_tjs::HostTag::NONE)
            .method("Unknown", "Unknown")
            .unwrap();
        let error = vm
            .execute(&compile("fatal", source).unwrap(), &mut (), &mut 100)
            .unwrap_err();
        assert!(error.downcast_ref::<VmAbort>().is_some(), "{error:#}");
    }
}
#[test]
fn thrown_object_preserves_identity_and_handlers_unwind_with_scopes() {
    let source = "var o=%['message'=>'original']; try{with(o){try{throw o;}catch(e){e.message='changed';throw e;}}}catch(e){return (e===o) && (e.message=='changed');}";
    let result = Vm::default()
        .execute(&compile("unwind", source).unwrap(), &mut (), &mut 1000)
        .unwrap();
    assert_eq!(result, Value::Integer(1));
}

#[test]
fn adjacent_strings_require_whitespace_and_matching_delimiters() {
    for source in ["return 'a' /*comment*/ 'b';", "return 'a' \"b\";"] {
        assert!(compile("adjacent", source).is_err(), "{source}");
    }
}

#[test]
fn invalid_builtin_constructor_is_rejected_without_crashing() {
    // Constructing from an invalidated Array/RegExp class crashes the isolated
    // target executable. This safety regression is not an oracle agreement case.
    let source = "var a=new RegExp('x');invalidate RegExp;try{new RegExp('y');}catch(e){return isvalid a;}return 0;";
    let value = Vm::default()
        .execute(
            &compile("invalid native class", source).unwrap(),
            &mut (),
            &mut 1000,
        )
        .unwrap();
    assert_eq!(value, Value::Integer(1));
}
