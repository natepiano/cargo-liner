mod constants;
#[cfg(test)]
mod fixture;
mod formatter;
mod function_collector;
mod function_length_plan;

#[cfg(test)]
pub(super) use fixture::FunctionLengthFixture;
pub(super) use function_length_plan::FunctionLengthPlan;
