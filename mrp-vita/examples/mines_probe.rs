//! Unmodified winmine: physical touch -> InteractionRouter -> real worker.
//! cargo run --features skymrp --example mines_probe -- ROOT OUT [x:y,...]
//! Saves changed RGB565 frames and losslessly expanded PPM; convert PPM to PNG externally.
#[cfg(feature = "skymrp")]
use mrp_vita_host::{catalog::Catalog, control::{Command,Phase}, interaction::{InteractionLayout,InteractionRouter,TouchContact}, session::SessionManager};
#[cfg(feature = "skymrp")]
use std::{path::PathBuf,time::{Instant,Duration}};
#[cfg(not(feature = "skymrp"))]
fn main() { eprintln!("mines_probe requires --features skymrp"); }
#[cfg(feature = "skymrp")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args=std::env::args().skip(1);
    let root=PathBuf::from(args.next().expect("isolated games directory"));
    let out=PathBuf::from(args.next().expect("output directory"));
    let actions=args.next().unwrap_or_else(||"120:160".into());
    std::fs::create_dir_all(&out)?;
    let bytes=std::fs::read(root.join("winmine.mrp"))?;
    let word=|i|u32::from_le_bytes(bytes[i..i+4].try_into().unwrap()) as usize;
    let mut pos=word(12);let end=word(4)+8;let mut entries=Vec::new();
    while pos<end {let n=word(pos);pos+=4;entries.push(String::from_utf8_lossy(&bytes[pos..pos+n]).trim_end_matches('\0').to_string());pos+=n+12;}
    let native=entries.iter().any(|s|s=="cfunction.ext"||s=="logo.ext");
    println!("MINES_ENTRY entries={entries:?} runtime={} (hosted native entry preferred)",if native{"Mini"}else{"Full"});
    let catalog=Catalog::scan(root)?;
    let id=catalog.games().iter().find(|g|g.metadata.as_ref().is_some_and(|m|m.file_name=="winmine.mrp")).ok_or("winmine missing")?.id.clone();
    let mut session=SessionManager::new(catalog);
    let mut router=InteractionRouter::default();
    let layout=InteractionLayout::shared();
    let viewport=layout.viewport((240,320))?;
    println!("MINES_TOUCH viewport={viewport:?} host-only=true actions={actions}");
    let actions:Vec<_>=actions.split(',').filter(|s|!s.is_empty()).map(|s|{
        if s=="softleft" {
            let c=layout.controls.iter().find(|c|c.key==17).unwrap();
            TouchContact{id:1,x:(c.rect.x+c.rect.width/2.)*2.,y:(c.rect.y+c.rect.height/2.)*2.}
        } else {
            let (x,y)=s.split_once(':').expect("guest x:y");
            TouchContact{id:1,x:viewport.x+x.parse::<f32>().unwrap()*viewport.width/240.,y:viewport.y+y.parse::<f32>().unwrap()*viewport.height/320.}
        }
    }).collect();
    session.command(Command::Start{game_id:id})?;
    let start=Instant::now();let mut next=0;let mut release=None;let mut frames=0;let mut previous=Vec::<u8>::new();let mut stopped=false;
    loop {
        session.tick();
        let now=start.elapsed().as_millis();
        if let Some(frame)=session.take_frame()? {
            let changed=if previous.len()==frame.pixels.len(){previous.chunks_exact(2).zip(frame.pixels.chunks_exact(2)).filter(|(a,b)|a!=b).count()}else{(frame.width*frame.height) as usize};
            if changed>0 {
                frames+=1;
                let hash=frame.pixels.iter().fold(0xcbf29ce484222325u64,|h,b|(h^u64::from(*b)).wrapping_mul(0x100000001b3));
                println!("MINES_FRAME frame={frames} input_count={next} elapsed_ms={now} changed_pixels={changed} hash={hash:016x} size={}x{}",frame.width,frame.height);
                let stem=format!("frame-{frames:04}-input-{next:02}");
                std::fs::write(out.join(format!("{stem}.rgb565")),&frame.pixels)?;
                let mut ppm=format!("P6\n{} {}\n255\n",frame.width,frame.height).into_bytes();
                for p in frame.pixels.chunks_exact(2){let v=u16::from_ne_bytes([p[0],p[1]]);ppm.extend_from_slice(&[((v>>11)*255/31)as u8,(((v>>5)&63)*255/63)as u8,((v&31)*255/31)as u8]);}
                std::fs::write(out.join(format!("{stem}.ppm")),ppm)?;
                previous=frame.pixels.to_vec();
            }
        }
        if !stopped && session.state().phase==Phase::Running {
            let touch=if let Some(deadline)=release {
                if now>=deadline {release=None;None}else{Some(actions[next-1])}
            } else if next<actions.len() && now>=1200+next as u128*650 {
                let t=actions[next];next+=1;release=Some(now+100);println!("MINES_TOUCH physical input={next} contact={t:?} elapsed_ms={now}");Some(t)
            } else {None};
            let touches:Vec<_>=touch.into_iter().collect();
            let routed=router.update(true,0,&touches,(240,320));
            if !routed.keys.is_empty() || !routed.pointer.is_empty() {println!("MINES_TOUCH output={routed:?}");}
            session.send_key_edges(&routed.keys)?;
            for edge in routed.pointer {session.send_pointer_edge(edge)?;}
            assert!(!routed.request_menu);
            if next==actions.len() && release.is_none() && now>=2400+actions.len() as u128*650 {
                session.command(Command::Stop{})?;stopped=true;
            }
        }
        if stopped && !session.has_worker(){println!("MINES_COMPLETE frames={frames} inputs={next} state={:?}",session.state());break;}
        if start.elapsed()>Duration::from_secs(120){return Err(format!("probe timed out: {:?}",session.state()).into());}
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}
