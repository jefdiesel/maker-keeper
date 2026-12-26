{
  description = "maker_keeper - operator automation for a Logos atomic-swap maker";

  # The builder provides the code generator and the logos-rust-sdk source the
  # crate links, so there is no SDK input to keep in sync here.
  inputs = {
    logos-module-builder.url = "github:logos-co/logos-module-builder";
  };

  outputs = inputs@{ logos-module-builder, ... }:
    logos-module-builder.lib.mkLogosModule {
      src = ./.;
      configFile = ./metadata.json;
      flakeInputs = inputs;
    };
}
