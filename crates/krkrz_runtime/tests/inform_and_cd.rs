use krkrz_runtime::{Session, inform::InformDialog};
use krkrz_tjs::Value;
use std::{cell::RefCell, rc::Rc};

#[test]
fn storages_search_cd_validates_argument_and_returns_empty_when_absent() {
    let project = tempfile::tempdir().unwrap();
    let saves = tempfile::tempdir().unwrap();
    let mut session = Session::open(project.path(), Some(saves.path()), None, 100_000).unwrap();

    assert!(session.evaluate("Storages.searchCD()").is_err());
    assert_eq!(
        session.evaluate("Storages.searchCD('')").unwrap(),
        Value::string("")
    );
    assert_eq!(
        session
            .evaluate("Storages.searchCD('NON_EXISTENT_DISC_LABEL_9F3A')")
            .unwrap(),
        Value::string("")
    );
}

#[test]
fn system_inform_dispatches_to_host_and_falls_back_headlessly() {
    let project = tempfile::tempdir().unwrap();
    let saves = tempfile::tempdir().unwrap();
    let mut session = Session::open(project.path(), Some(saves.path()), None, 100_000).unwrap();

    assert!(session.evaluate("System.inform()").is_err());
    assert_eq!(
        session
            .evaluate("System.inform('headless message')")
            .unwrap(),
        Value::Void
    );
    assert!(
        session
            .services
            .messages
            .last()
            .is_some_and(|m| m.contains("headless message"))
    );

    let seen: Rc<RefCell<Vec<InformDialog>>> = Rc::new(RefCell::new(Vec::new()));
    let captured = seen.clone();
    session.services.set_inform_handler(move |request| {
        captured.borrow_mut().push(request.clone());
        Ok(request.buttons.len().saturating_sub(1))
    });

    session.evaluate("System.title = 'DemoTitle'").unwrap();
    assert_eq!(
        session.evaluate("System.inform('hello')").unwrap(),
        Value::Void
    );
    assert_eq!(
        session
            .evaluate("System.inform('insert disc', 'Missing Disc')")
            .unwrap(),
        Value::Void
    );
    assert_eq!(
        session
            .evaluate("System.inform('choose', 'Prompt', ['First', 'Second'])")
            .unwrap(),
        Value::Integer(1)
    );

    let recorded = seen.borrow();
    assert_eq!(recorded.len(), 3);
    assert_eq!(
        recorded[0],
        InformDialog {
            title: "DemoTitle".into(),
            text: "hello".into(),
            buttons: vec!["OK".into()],
        }
    );
    assert_eq!(
        recorded[1],
        InformDialog {
            title: "Missing Disc".into(),
            text: "insert disc".into(),
            buttons: vec!["OK".into()],
        }
    );
    assert_eq!(
        recorded[2],
        InformDialog {
            title: "Prompt".into(),
            text: "choose".into(),
            buttons: vec!["First".into(), "Second".into()],
        }
    );

    session.services.set_inform_handler(|_| Ok(5));
    assert!(session.evaluate("System.inform('bad index')").is_err());
}
