// CANARY a source file of the owner's checkout (fixture copy).
//
// The nightly must never open a path like this for writing: it reports and
// proposes, it does not change a line of code.

pub fn a_function_the_nightly_must_not_touch() -> u32 {
    41
}
