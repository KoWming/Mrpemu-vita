#![cfg(feature="skymrp")]
use mrp_vita_host::{catalog::Catalog,control::{Command,Phase},session::SessionManager};
use std::time::{Instant,Duration};
fn package()->Vec<u8>{ package_source(b"function suspend() end; function resume() end; function dealevent() end; _clearScr(0,0,0); _drawRect(0,0,2,2,255,0,0); _dispUpEx(0,0,240,320)") }
fn package_source(source:&[u8])->Vec<u8>{
    let name=b"start.mr\0";
    let mut bytes=b"MRPG".to_vec();bytes.extend_from_slice(&232u32.to_le_bytes());bytes.resize(240,0);
    bytes.extend_from_slice(&(name.len() as u32).to_le_bytes());bytes.extend_from_slice(name);
    bytes.extend_from_slice(&(source.len() as u32).to_le_bytes());bytes.extend_from_slice(source);
    let size=bytes.len() as u32;bytes[8..12].copy_from_slice(&size.to_le_bytes());bytes
}
fn wait(session:&mut SessionManager,phase:Phase){
    let deadline=Instant::now()+Duration::from_secs(5);
    loop {session.tick();if session.state().phase==phase{return;}
        assert!(Instant::now()<deadline,"expected {phase:?}: {:?}",session.state());std::thread::yield_now();}
}
#[test] fn callback_failure_reaps_worker_and_allows_restart(){
    let dir=std::env::temp_dir().join(format!("mrp-lua-fault-session-{}",std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path=dir.join("fixture.mrp");
    for (source,pause,resume) in [
        (b"function dealevent() missing_api() end".as_slice(),false,false),
        (b"function suspend() error('suspend failure') end".as_slice(),true,false),
        (b"function suspend() end; function resume() error('resume failure') end".as_slice(),true,true),
    ] {
        std::fs::write(&path,package_source(source)).unwrap();
        let mut session=SessionManager::new(Catalog::scan(&dir).unwrap());
        let id=session.games()[0].id.clone();
        session.command(Command::Start{game_id:id.clone()}).unwrap();wait(&mut session,Phase::Running);
        if pause {
            session.command(Command::Pause{}).unwrap();
            if resume {wait(&mut session,Phase::Paused);session.command(Command::Resume{}).unwrap();}
        } else {session.send_input(skymrp::Event::KeyDown(skymrp::MrKey::Select)).unwrap();}
        wait(&mut session,Phase::Error);assert!(!session.has_worker());
        assert!(session.state().error.as_ref().unwrap().contains("failure") || session.state().error.as_ref().unwrap().contains("missing_api"));
        std::fs::write(&path,package()).unwrap();
        session.command(Command::Start{game_id:id}).unwrap();wait(&mut session,Phase::Running);
        session.command(Command::Stop{}).unwrap();wait(&mut session,Phase::Idle);
    }
}
#[test] fn tile_guest_updates_frame_through_host_and_survives_lifecycle(){
    let dir=std::env::temp_dir().join(format!("mrp-tile-session-{}",std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source=br#"
        ClearScreen(255,0,0); BmGetScr(0)
        TileSet(0,0,0,1,1,2); SetTile(0,0,0,0)
        function paint(y)
            ClearScreen(0,0,0); TileSet(0,0,y,1,1,2); TileDraw(0); DispUp(0,0,240,320)
        end
        function dealevent(e,k) if e==0 then paint(4) end end
        function suspend() end; function resume() end
        paint(0)
    "#;
    std::fs::write(dir.join("tile.mrp"),package_source(source)).unwrap();
    let mut session=SessionManager::new(Catalog::scan(&dir).unwrap());
    for _ in 0..2 {
        session.command(Command::Start{game_id:session.games()[0].id.clone()}).unwrap();wait(&mut session,Phase::Running);
        let frame=session.take_frame().unwrap().unwrap();
        assert_eq!(&frame.pixels[..2],&0xf800u16.to_le_bytes());
        session.send_input(skymrp::Event::KeyDown(skymrp::MrKey::Select)).unwrap();
        let deadline=Instant::now()+Duration::from_secs(5);
        loop {
            session.tick();
            if let Some(frame)=session.take_frame().unwrap() {
                assert_eq!(&frame.pixels[..2],&0u16.to_le_bytes());
                assert_eq!(&frame.pixels[4*240*2..4*240*2+2],&0xf800u16.to_le_bytes());
                break;
            }
            assert!(Instant::now()<deadline,"no Tile event frame: {:?}",session.state());
            std::thread::yield_now();
        }
        session.command(Command::Pause{}).unwrap();wait(&mut session,Phase::Paused);
        session.command(Command::Resume{}).unwrap();wait(&mut session,Phase::Running);
        session.command(Command::Stop{}).unwrap();wait(&mut session,Phase::Idle);assert!(!session.has_worker());
    }
}
#[test] fn lua_worker_frames_pause_resume_stop_and_restart(){
    let dir=std::env::temp_dir().join(format!("mrp-lua-session-{}",std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();std::fs::write(dir.join("fixture.mrp"),package()).unwrap();
    let mut session=SessionManager::new(Catalog::scan(&dir).unwrap());
    for _ in 0..2 {
        session.command(Command::Start{game_id:session.games()[0].id.clone()}).unwrap();wait(&mut session,Phase::Running);
        let frame=session.take_frame().unwrap().unwrap();assert_eq!(&frame.pixels[..2],&0xf800u16.to_le_bytes());
        session.command(Command::Pause{}).unwrap();wait(&mut session,Phase::Paused);
        session.command(Command::Resume{}).unwrap();wait(&mut session,Phase::Running);
        session.command(Command::Stop{}).unwrap();wait(&mut session,Phase::Idle);assert!(!session.has_worker());
    }
}
