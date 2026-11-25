{
  description = "LEZ Vesting Basecamp QML view (skeleton, mock backend)";

  inputs = {
    logos-module-builder.url = "github:logos-co/logos-module-builder";

    # Packaging tool, pinned the way lez-faucet does (see its faucet-ui/flake.nix for why the pin matters).
    nix-bundle-lgx.url = "github:logos-co/nix-bundle-lgx";

    # When the core module exists, add it here; the input name must equal the dependency name in
    # metadata.json (see README, "Swapping the mock for the real module"):
    #   vesting_module.url = "path:../vesting-module";
  };

  outputs = inputs@{ logos-module-builder, ... }:
    let
      base = logos-module-builder.lib.mkLogosQmlModule {
        src = ./.;
        configFile = ./metadata.json;
        flakeInputs = inputs;
      };
    in
    base // (
      if base ? apps then {
        apps = builtins.mapAttrs (_system: apps:
          apps // { app = apps.default; }
        ) base.apps;
      } else {}
    );
}
