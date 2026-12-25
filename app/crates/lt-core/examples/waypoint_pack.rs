//! Puts a route on a title program as the Pathfinder page does, to compare with the decomp's
//! `mods/waypoint/waypoint.py --ovr`.
//!
//! usage: waypoint_pack <ovr/1> <route.json> <out>
//!
//! `route.json` is the planner's (`speedrun_route`, a list of stops) or the page's own (an object
//! with `waypoints`).

use lt_core::edit::waypoint::{self, Route};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 4 {
        eprintln!("usage: waypoint_pack <ovr/1> <route.json> <out>");
        std::process::exit(2);
    }
    let ovr = std::fs::read(&a[1]).expect("the title program");
    let json = std::fs::read_to_string(&a[2]).expect("the route");
    let route: Route = if json.trim_start().starts_with('[') {
        waypoint::from_planner(&json).unwrap_or_else(|e| panic!("{}", e.message))
    } else {
        serde_json::from_str(&json).expect("a route")
    };
    match waypoint::set(&ovr, None, Some(&route)) {
        Ok((out, s)) => {
            std::fs::write(&a[3], &out).expect("write");
            println!("{}: {} -> {} bytes; {} spots ({} stops of {}), {} turns, {} bytes of {} left; within {} of the walked lines", a[3], ovr.len(), out.len(), s.spots, s.stops, s.max_stops, s.turns, s.room - s.bytes, s.room, s.smooth);
            for t in &s.thinned {
                println!("  waypoint {}: thinned to 31 turns, within {}", t.waypoint + 1, t.within);
            }
        }
        Err(e) => {
            eprintln!("{}: {}", e.code, e.message);
            std::process::exit(1);
        }
    }
}
