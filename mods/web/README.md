# web

## What it is for

A page in the browser: the root capability `Window`, whose frames bring the keys, the mouse, the
wheel and the size.

## What it does not do

- It draws nothing: `present`, in `mods/gpu`, shows an image.

## Where to start reading

- `src/lib.moddil`: `Window`, and a frame's input.

## What must stay true

- Each frame has the input that came since the one before: none is lost between two.

## How to check a change

- It has no tests of its own, since it runs only in a page: `examples/mandelbulb/web` uses it, and
  the CLI's browser tests (`cargo nextest run -p moddil-cli --test web`) run that.
