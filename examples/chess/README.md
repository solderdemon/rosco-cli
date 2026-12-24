# Chessboard

Pieces to push around with a mouse or a keyboard. It knows no rules, so any piece
goes anywhere.

```sh
rosco run --ui
```

Click the picture to hand your mouse and keyboard to the program, and press Esc to
get them back. On a board it needs the SolderDemon video card and GPIO card, and
the PS/2 adapter on the GPIO card's header J2.

- `main.c` is the program.
- `pieces.h` is drawn by `make_pieces.py`. Change the shapes there and run it.
- `video.*`, `font8x8.c`, `gpio.*` and `ps2.*` are the cards' drivers, copied from
  their hardware projects.
- `machine.h` has the two functions `ps2.c` needs from rosco_m68k's own library,
  because this project uses newlib.
