use super::*;

#[test]
fn environment_lease_rejects_reentry_without_clearing_outer_borrow() {
    let context = LuaContext::new(1);
    let outer = context.borrow_environment().unwrap();
    assert!(context.borrow_environment().is_err());
    assert!(context.environment_borrowed.get());
    drop(outer);
    assert!(!context.environment_borrowed.get());
    assert!(context.borrow_environment().is_ok());
}

#[test]
fn instruction_hook_rejects_native_reentry_before_dereferencing_environment() {
    let context = Rc::new(LuaContext::new(1));
    let lua = create_lua(Rc::clone(&context)).unwrap();
    // Model a native extension retaining its &mut Environment while it invokes
    // Lua. There is intentionally no active pointer: the lease must fail first.
    let _native_borrow = context.borrow_environment().unwrap();
    let error = lua.load("while true do end").exec().unwrap_err();
    assert!(error.to_string().contains("Reentrant Lua Environment access"), "{error}");
    assert!(context.environment_borrowed.get());
}
