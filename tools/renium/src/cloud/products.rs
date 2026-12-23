//! Developer products: the requests of the route table, with their form fields
//! as options.
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::{Value, json};

use super::routes::{
    Access, RouteArgs, check_options, resolve_action, run as run_route, write_output,
};

#[derive(Args)]
pub(super) struct ProductArgs {
    #[command(flatten)]
    pub(super) route: RouteArgs,
    #[arg(long, help = "New name (update)")]
    name: Option<String>,
    #[arg(long, help = "Description (create, update)")]
    description: Option<String>,
    #[arg(
        long,
        value_name = "ROBUX",
        value_parser = clap::value_parser!(u32).range(1..=1_000_000_000),
        help = "Price (create, update)"
    )]
    price: Option<u32>,
    #[arg(long, value_name = "PATH", help = "Icon (create, update)")]
    image: Option<PathBuf>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", help = "Put on sale, or =false off sale (create, update)")]
    for_sale: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", help = "Regional pricing (create, update)")]
    regional_pricing: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", help = "Managed pricing (create, update)")]
    managed_pricing: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", help = "Show on the experience's store page (update)")]
    store_page: Option<bool>,
}

pub(super) fn run(access: &Access, args: ProductArgs) -> Result<Value> {
    let mut route = args.route;
    let action = resolve_action("product", route.action.as_deref())?;
    let fields = [
        ("--name", "name", args.name.map(Value::from)),
        (
            "--description",
            "description",
            args.description.map(Value::from),
        ),
        ("--price", "price", args.price.map(Value::from)),
        ("--for-sale", "isForSale", args.for_sale.map(Value::from)),
        (
            "--regional-pricing",
            "isRegionalPricingEnabled",
            args.regional_pricing.map(Value::from),
        ),
        (
            "--managed-pricing",
            "isManagedPricingEnabled",
            args.managed_pricing.map(Value::from),
        ),
        (
            "--store-page",
            "storePageEnabled",
            args.store_page.map(Value::from),
        ),
    ];
    let mut given = fields
        .each_ref()
        .map(|(option, _, value)| (*option, value.is_some()))
        .to_vec();
    given.push(("--image", args.image.is_some()));
    check_options("product", action, &route, &given)?;
    for (_, field, value) in fields {
        route
            .form
            .extend(value.map(|value| format!("{field}={value}")));
    }
    let image = args
        .image
        .map(|path| format!("imageFile={}", path.display()));
    route.file.extend(image);
    let done = match action {
        "create" => "created",
        "update" => "updated",
        _ => return run_route("product", access, route, |_| {}),
    };
    if action == "update" && route.form.is_empty() && route.file.is_empty() {
        bail!("Name what to change, such as `rbx oc product update PRODUCT --price 50`");
    }
    let output = route.output.take();
    let mut values = route.values.clone();
    let written = run_route("product", access, route, |_| {})?;
    if action == "create" {
        let id = written.get("productId");
        let id = id.context("Roblox created the product but did not return its ID")?;
        values = vec![id.as_str().map_or_else(|| id.to_string(), str::to_string)];
    }
    let shown = RouteArgs {
        action: Some("get".into()),
        values,
        ..Default::default()
    };
    let product = run_route("product", access, shown, |_| {})?;
    let result = json!({ done: true, "product": product });
    match output {
        Some(path) => write_output(&path, &result, false),
        None => Ok(result),
    }
}
