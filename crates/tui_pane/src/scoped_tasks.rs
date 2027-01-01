/// Runs two tasks on their own OS threads and returns the left and the right result.
///
/// The tasks do not wait in a rayon queue, so a full rayon pool cannot delay their start. The
/// left task is joined first. A panic in a task continues in the caller.
pub fn run_scoped_pair<A: Send, B: Send>(
    left: impl FnOnce() -> A + Send,
    right: impl FnOnce() -> B + Send,
) -> (A, B) {
    std::thread::scope(|scope| {
        let left = scope.spawn(left);
        let right = scope.spawn(right);
        let left = left
            .join()
            .unwrap_or_else(|error| std::panic::resume_unwind(error));
        let right = right
            .join()
            .unwrap_or_else(|error| std::panic::resume_unwind(error));
        (left, right)
    })
}
