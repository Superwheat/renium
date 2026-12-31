mod defaults_place;
mod generate;
mod values;

use std::{fs, path::Path};

use anyhow::Context;
use clap::Parser;
use rbx_reflection_database::dump::Dump;

use self::{
    defaults_place::DefaultsPlaceSubcommand, generate::GenerateSubcommand, values::ValuesSubcommand,
};

#[derive(Debug, Parser)]
#[clap(author, version, about)]
pub struct Args {
    #[clap(subcommand)]
    pub subcommand: Subcommand,
}

#[derive(Debug, Parser)]
pub enum Subcommand {
    DefaultsPlace(DefaultsPlaceSubcommand),
    Generate(GenerateSubcommand),
    Values(ValuesSubcommand),
}

impl Args {
    pub fn run(&self) -> anyhow::Result<()> {
        match &self.subcommand {
            Subcommand::DefaultsPlace(sub) => sub.run(),
            Subcommand::Generate(sub) => sub.run(),
            Subcommand::Values(sub) => sub.run(),
        }
    }
}

fn read(api_dump: &Path) -> anyhow::Result<Vec<u8>> {
    fs::read(api_dump).context("Could not read API dump")
}

fn parse(api_dump: &[u8]) -> anyhow::Result<Dump<'_>> {
    serde_json::from_slice(api_dump).context("Invalid API dump")
}
